// seki's commands besides serving the UI: bring a repo in, read and put plans, write a project back
// out. Each prints what it did, or fails with why.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::import::{export, import, import_runs, new_project, run_files_dir};
use crate::plans::{self, Version};
use crate::project::Project;
use crate::projects::{self, ProjectRecord};
use crate::runs;

const USAGE: &str = "usage:
  seki new <repo>                               start an empty project for a repo checkout
  seki serve [project]                          serve the UI: the only project, or the one named; with none, set one up
  seki import <repo>                            bring a repo's seki/ folder and runs into the database
  seki projects                                 list projects
  seki project get <project>                    print a project's settings (project.yaml)
  seki project put <project>                    replace them with the YAML on stdin; every plan must still compile
  seki plan list <project>                      list a project's plans and their head versions
  seki plan get <project> <path> [--version ID] print a plan's source
  seki plan put <project> <path> [--author A]   compile the YAML on stdin and store it as a new version
  seki plan versions <project> <path>           list a plan's versions, newest first
  seki runs <project> <path> <env>              list a plan's runs on an environment, newest first
  seki export <project> <dir>                   write a project as a seki/ folder into a new dir

The database is $SEKI_DB, else ~/.local/share/seki/seki.redb.";

/// A command, as parsed from the command line: stdin read and paths made absolute, so the same
/// command can run here or in a running seki server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum Command {
    New { repo: PathBuf },
    Import { repo: PathBuf },
    Projects,
    ProjectGet { project: String },
    ProjectPut { project: String, settings: String },
    PlanList { project: String },
    PlanGet { project: String, path: String, version: Option<String> },
    PlanPut { project: String, path: String, author: String, source: String },
    PlanVersions { project: String, path: String },
    Runs { project: String, path: String, env: String },
    Export { project: String, dir: PathBuf },
}

/// Run the command in args (without the program name). What to print, or why it failed. The
/// database is opened here, unless a seki server has it open: then that server runs the command.
pub async fn run(args: &[String]) -> Result<String, String> {
    let Some(command) = parse(args)? else { return Ok(USAGE.to_string()) };
    let path = Db::default_path();
    match Db::open_unless_held(&path)? {
        Some(db) => execute(&db, command),
        None => remote(&path, command).await,
    }
}

/// The command args name, or None for help.
fn parse(args: &[String]) -> Result<Option<Command>, String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (s, abs) = (|x: &str| x.to_string(), absolute);
    let command = match args.as_slice() {
        ["help" | "--help" | "-h"] => return Ok(None),
        ["new", repo] => Command::New { repo: abs(repo)? },
        ["import", repo] => Command::Import { repo: abs(repo)? },
        ["projects"] => Command::Projects,
        ["project", "get", project] => Command::ProjectGet { project: s(project) },
        ["project", "put", project] => Command::ProjectPut { project: s(project), settings: stdin()? },
        ["plan", "list", project] => Command::PlanList { project: s(project) },
        ["plan", "get", project, path] => Command::PlanGet { project: s(project), path: s(path), version: None },
        ["plan", "get", project, path, "--version", id] => Command::PlanGet { project: s(project), path: s(path), version: Some(s(id)) },
        ["plan", "put", project, path] => Command::PlanPut { project: s(project), path: s(path), author: s("cli"), source: stdin()? },
        ["plan", "put", project, path, "--author", author] => {
            Command::PlanPut { project: s(project), path: s(path), author: s(author), source: stdin()? }
        }
        ["plan", "versions", project, path] => Command::PlanVersions { project: s(project), path: s(path) },
        ["runs", project, path, env] => Command::Runs { project: s(project), path: s(path), env: s(env) },
        ["export", project, dir] => Command::Export { project: s(project), dir: abs(dir)? },
        _ => return Err(USAGE.to_string()),
    };
    Ok(Some(command))
}

/// Run a command against an open database.
pub fn execute(db: &Db, command: Command) -> Result<String, String> {
    match command {
        Command::New { repo } => cmd_new(db, &repo),
        Command::Import { repo } => cmd_import(db, &repo),
        Command::Projects => cmd_projects(db),
        Command::ProjectGet { project } => cmd_project_get(db, &project),
        Command::ProjectPut { project, settings } => cmd_project_put(db, &project, &settings),
        Command::PlanList { project } => cmd_list(db, &project),
        Command::PlanGet { project, path, version } => cmd_get(db, &project, &path, version.as_deref()),
        Command::PlanPut { project, path, author, source } => cmd_put(db, &project, &path, &author, &source),
        Command::PlanVersions { project, path } => cmd_versions(db, &project, &path),
        Command::Runs { project, path, env } => cmd_runs(db, &project, &path, &env),
        Command::Export { project, dir } => cmd_export(db, &project, &dir),
    }
}

/// What a seki server is asked to run: the command, and the database the caller meant.
#[derive(Debug, Serialize, Deserialize)]
pub struct Remote {
    pub db: PathBuf,
    pub command: Command,
}

/// Have the seki server on 127.0.0.1:$SEKI_PORT (default 5656) run command. It refuses one meant
/// for another database.
async fn remote(db: &Path, command: Command) -> Result<String, String> {
    let held = || format!("{} is open in another seki, and no seki server that has it answers on {}", db.display(), server_url());
    let response = reqwest::Client::new()
        .post(format!("{}/api/command", server_url()))
        .json(&Remote { db: db.to_path_buf(), command })
        .send()
        .await
        .map_err(|_| held())?;
    let ok = response.status().is_success();
    let text = response.text().await.map_err(|e| format!("{}: {e}", server_url()))?;
    if ok {
        Ok(text)
    } else {
        Err(text)
    }
}

pub fn server_url() -> String {
    format!("http://127.0.0.1:{}", server_port())
}

pub fn server_port() -> u16 {
    std::env::var("SEKI_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(5656)
}

fn absolute(path: &str) -> Result<PathBuf, String> {
    std::path::absolute(path).map_err(|e| format!("{path}: {e}"))
}

fn stdin() -> Result<String, String> {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).map_err(|e| format!("stdin: {e}"))?;
    Ok(text)
}

fn cmd_new(db: &Db, repo: &Path) -> Result<String, String> {
    let record = new_project(db, repo, None)?;
    let name = record.name();
    let on_github = record.repo.as_ref().map(|r| format!(" ({r})")).unwrap_or_default();
    Ok(format!("started {name}{on_github} in {}. Run `seki serve` and fill in its settings page.", db.path.display()))
}

fn cmd_import(db: &Db, repo: &Path) -> Result<String, String> {
    let plans = import(db, repo)?;
    let runs = import_runs(db, &plans.project, &run_files_dir(&plans.project))?;
    let mut out = vec![format!(
        "imported {}{} into {}: {} plans, {} with a new version, {} runs",
        plans.project,
        plans.repo.as_ref().map(|r| format!(" ({r})")).unwrap_or_default(),
        db.path.display(),
        plans.plans,
        plans.new_versions.len(),
        runs.runs,
    )];
    out.extend(plans.new_versions.iter().map(|p| format!("  new version: {p}")));
    out.extend(plans.skipped.iter().map(|(p, e)| format!("  skipped {p}: {}", e.replace('\n', "; "))));
    out.extend(runs.bad.iter().map(|e| format!("  unreadable run: {e}")));
    Ok(out.join("\n"))
}

fn cmd_projects(db: &Db) -> Result<String, String> {
    let projects = db.read(projects::list)?;
    Ok(projects
        .iter()
        .map(|p| {
            let envs: Vec<&str> = p.settings.environments.iter().map(|e| e.name.as_str()).collect();
            format!("{}\t{}\t{}\t{}", p.name(), p.repo.as_deref().unwrap_or("-"), p.checkout.display(), envs.join(","))
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

fn cmd_project_get(db: &Db, project: &str) -> Result<String, String> {
    let record = db.read(|tx| projects::load(tx, project))?;
    serde_yaml::to_string(&record.settings).map(|y| y.trim_end().to_string()).map_err(|e| e.to_string())
}

fn cmd_project_put(db: &Db, project: &str, settings: &str) -> Result<String, String> {
    let settings: Project = serde_yaml::from_str(settings).map_err(|e| format!("settings: {e}"))?;
    if settings.name != project {
        return Err(format!("the settings are for `{}`, not `{project}`", settings.name));
    }
    db.write(|tx| {
        let record = ProjectRecord { settings, ..projects::load(tx, project)? };
        projects::save(tx, &record)?;
        plans::check_heads(tx, &record).map_err(|e| format!("not saved: these plans no longer compile:\n{e}"))
    })?;
    Ok(format!("{project}: settings saved"))
}

fn cmd_list(db: &Db, project: &str) -> Result<String, String> {
    let heads = db.read(|tx| {
        projects::load(tx, project)?;
        plans::heads(tx, project)
    })?;
    Ok(heads.iter().map(|(path, head)| format!("{path}\t{}", head.version)).collect::<Vec<_>>().join("\n"))
}

fn cmd_get(db: &Db, project: &str, path: &str, id: Option<&str>) -> Result<String, String> {
    let version = db.read(|tx| {
        let id = match id {
            Some(id) => id.to_string(),
            None => plans::head(tx, project, path)?.ok_or(format!("no plan `{path}` in {project}"))?.version,
        };
        plans::version(tx, &id)
    })?;
    if version.project != project || version.path != crate::project::flow_path(path) {
        return Err(format!("version {} is {} in {}, not {path}", version.id, version.path, version.project));
    }
    Ok(version.source.trim_end().to_string())
}

fn cmd_put(db: &Db, project: &str, path: &str, author: &str, source: &str) -> Result<String, String> {
    let put = db.write(|tx| plans::put(tx, project, path, source, author))?;
    let v = &put.version;
    let mut out = vec![if put.changed {
        format!("{}: new version {}{}", v.path, v.id, v.parent.as_ref().map(|p| format!(" (was {p})")).unwrap_or_default())
    } else {
        format!("{}: unchanged at {}", v.path, v.id)
    }];
    out.extend(put.dependents.iter().map(|d| format!("{}: new version {} because it uses {}", d.path, d.id, v.path)));
    Ok(out.join("\n"))
}

fn cmd_versions(db: &Db, project: &str, path: &str) -> Result<String, String> {
    let versions: Vec<Version> = db.read(|tx| plans::history(tx, project, path))?;
    if versions.is_empty() {
        return Err(format!("no plan `{path}` in {project}"));
    }
    Ok(versions.iter().map(|v| format!("{}\t{}\t{}", v.id, v.created_at, v.author)).collect::<Vec<_>>().join("\n"))
}

fn cmd_runs(db: &Db, project: &str, path: &str, env: &str) -> Result<String, String> {
    let found = db.read(|tx| runs::of_plan(tx, project, &crate::project::flow_path(path), env))?;
    Ok(found
        .iter()
        .map(|r| format!("{}\t{}\t{}\t{}", r.id, r.started_at, r.finished_at.map(|f| f.to_string()).unwrap_or("-".into()), r.status))
        .collect::<Vec<_>>()
        .join("\n"))
}

fn cmd_export(db: &Db, project: &str, dir: &Path) -> Result<String, String> {
    let files: Vec<PathBuf> = export(db, project, dir)?;
    Ok(format!("wrote {} files to {}", files.len(), dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_settings_round_trip_and_keep_plans_compiling() {
        let db = crate::projects::tests::with_project();
        let yaml = execute(&db, Command::ProjectGet { project: "shop".into() }).unwrap();
        let with_flags = format!("{yaml}\nrelease:\n  flags:\n    migration: [expand]\n");
        execute(&db, Command::ProjectPut { project: "shop".into(), settings: with_flags }).unwrap();
        let back = execute(&db, Command::ProjectGet { project: "shop".into() }).unwrap();
        assert!(back.contains("migration:"), "{back}");
        let other = yaml.replacen("name: shop", "name: other", 1);
        assert!(execute(&db, Command::ProjectPut { project: "shop".into(), settings: other }).unwrap_err().contains("not `shop`"));
        let checkout = db.read(|tx| projects::load(tx, "shop")).unwrap().checkout;
        assert_eq!(checkout, std::path::PathBuf::from("/tmp/shop"), "repo, checkout and guide are kept");
    }

    #[test]
    fn parses_commands_with_absolute_paths() {
        let args = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(parse(&args(&["plan"])).unwrap_err().starts_with("usage:"));
        assert!(parse(&args(&["/Users/me/shop"])).unwrap_err().contains("seki serve"));
        assert_eq!(parse(&args(&["help"])).unwrap(), None);
        let Some(Command::Import { repo }) = parse(&args(&["import", "shop"])).unwrap() else { panic!() };
        assert!(repo.is_absolute() && repo.ends_with("shop"));
        let get = Command::PlanGet { project: "p".into(), path: "prs/1".into(), version: None };
        assert_eq!(parse(&args(&["plan", "get", "p", "prs/1"])).unwrap(), Some(get.clone()));
        let json = serde_json::to_string(&get).unwrap();
        assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), get, "commands travel to a server as JSON");
    }
}
