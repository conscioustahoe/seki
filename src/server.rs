// The web UI's API: the project, its flows, runs as they go, gate decisions and drafting releases.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::http::{header, HeaderValue};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures::stream;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tower_http::services::ServeDir;
use tower_http::set_header::SetResponseHeader;

use crate::cli::{self, Command, Remote};
use crate::db::Db;
use crate::exec::Executor;
use crate::flow::Flow;
use crate::gate::Decision;
use crate::git;
use crate::github;
use crate::import::{inspect, new_project};
use crate::machine::Machine;
use crate::merge::{self, Readiness, Tested};
use crate::plans::{self, Heads};
use crate::progress::Progress;
use crate::project::{Env, Project};
use crate::projects::{self, ProjectRecord};
use crate::release::{pr_numbers, pr_stub_yaml, release_yaml};
use crate::run::{self, Run, Runner, Selection, Status, StepResult};
use crate::runs;
use crate::secrets::{load_secrets, secrets_path, set_secret, with_answers, Secrets};
use crate::setup::{check_env, check_github, psql_commands};
use crate::store::{RunEntry, RunStore, RunSummary};
use crate::template::Vars;

/// Each running run's channel for decisions at its gates.
type Approvals = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<(usize, Decision)>>>>;

#[derive(Clone)]
struct AppState {
    db: Arc<Db>,
    /// The project this server shows, once there is one.
    open: Arc<RwLock<Option<Open>>>,
    approvals: Approvals,
}

/// The project a server shows, and its runs.
#[derive(Clone)]
struct Open {
    project: String,
    runs: Arc<RunStore>,
}

impl Open {
    fn new(db: Arc<Db>, project: &str) -> Self {
        Open { project: project.to_string(), runs: Arc::new(RunStore::new(db, project)) }
    }
}

impl AppState {
    fn open(&self) -> Result<Open, ApiError> {
        self.open.read().unwrap().clone().ok_or((StatusCode::NOT_FOUND, "no project yet: set one up".into()))
    }

    /// The project, with what this machine set up for each environment.
    fn record(&self) -> Result<ProjectRecord, ApiError> {
        let open = self.open()?;
        let mut record = self.db.read(|tx| projects::load(tx, &open.project)).map_err(bad)?;
        Machine::load().map_err(bad)?.apply(&mut record.settings);
        Ok(record)
    }

    /// The flow at path at its head version, for env.
    fn flow(&self, project: &str, path: &str, env: Option<&Env>) -> Result<Flow, String> {
        self.db.read(|tx| Flow::load(&Heads::new(tx, project), path, env))
    }
}

type ApiError = (StatusCode, String);

fn bad(e: String) -> ApiError {
    (StatusCode::BAD_REQUEST, e)
}

/// Serve the UI until stopped: for project, else the only project in the database. With none, the
/// UI sets one up.
pub async fn serve(project: Option<&str>) -> Result<(), String> {
    let db = Arc::new(Db::open(&Db::default_path())?);
    let names: Vec<String> = db.read(projects::list)?.iter().map(|p| p.name().to_string()).collect();
    let project = match project {
        Some(name) => Some(db.read(|tx| projects::load(tx, name))?.name().to_string()),
        None if names.len() > 1 => return Err(format!("name the project to serve: seki serve <{}>", names.join("|"))),
        None => names.into_iter().next(),
    };
    match &project {
        Some(name) => tracing::info!("{name} from {}", db.path.display()),
        None => tracing::info!("no project in {} yet: set one up in the UI", db.path.display()),
    }

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let open = project.map(|name| Open::new(db.clone(), &name));
    let state = AppState { db, open: Arc::new(RwLock::new(open)), approvals: Approvals::default() };

    let app = Router::new()
        .route("/api/setup", get(inspect_checkout).post(start_project))
        .route("/api/machine", get(get_machine))
        .route("/api/machine/psql", get(get_psql_commands))
        .route("/api/machine/{env}/secrets/{name}", put(put_secret))
        .route("/api/machine/{env}/database", put(put_database))
        .route("/api/checks", get(github_checks))
        .route("/api/checks/{env}", get(env_checks))
        .route("/api/project", get(get_project))
        .route("/api/flow", get(get_flow))
        .route("/api/settings", get(get_settings).put(put_settings))
        .route("/api/releases", post(add_release))
        .route("/api/prs", post(add_pr))
        .route("/api/merge", get(merge_status).post(merge_pr))
        .route("/api/runs", get(list_runs).post(start_run))
        .route("/api/runs/{id}", get(get_run))
        .route("/api/runs/{id}/approve", post(approve))
        .route("/api/command", post(command))
        // The UI changes with seki: browsers revalidate it on every load instead of keeping an old copy.
        .fallback_service(SetResponseHeader::overriding(
            ServeDir::new(root.join("ui")),
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache"),
        ))
        .with_state(state);

    let addr = SocketAddr::from(([127, 0, 0, 1], cli::server_port()));
    tracing::info!("seki on http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr).await.map_err(|e| format!("bind {addr}: {e}"))?;
    axum::serve(listener, app).await.map_err(|e| format!("serve: {e}"))
}

#[derive(Deserialize)]
struct CheckoutQuery {
    checkout: String,
}

/// What a project for the repo checked out at a folder would be: its name and GitHub repo.
async fn inspect_checkout(Query(q): Query<CheckoutQuery>) -> Result<Json<Value>, ApiError> {
    let found = inspect(std::path::Path::new(shellexpand_home(&q.checkout).as_str())).map_err(bad)?;
    Ok(Json(json!(found)))
}

/// `~/x` as the home folder's x, as a person types it.
fn shellexpand_home(path: &str) -> String {
    match path.trim().strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", std::env::var("HOME").unwrap_or_default()),
        None => path.trim().to_string(),
    }
}

#[derive(Deserialize)]
struct NewProject {
    checkout: String,
    name: String,
}

/// Start an empty project and show it.
async fn start_project(State(state): State<AppState>, Json(req): Json<NewProject>) -> Result<Json<Value>, ApiError> {
    let checkout = PathBuf::from(shellexpand_home(&req.checkout));
    let record = new_project(&state.db, &checkout, Some(&req.name)).map_err(bad)?;
    tracing::info!(project = record.name(), "started");
    *state.open.write().unwrap() = Some(Open::new(state.db.clone(), record.name()));
    Ok(Json(json!({ "name": record.name() })))
}

/// The settings as the settings page edits them: as data with the schema its form is drawn from,
/// and as YAML.
async fn get_settings(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let project = state.open()?.project;
    let yaml = cli::execute(&state.db, Command::ProjectGet { project: project.clone() }).map_err(bad)?;
    let settings = state.db.read(|tx| projects::load(tx, &project)).map_err(bad)?.settings;
    Ok(Json(json!({ "settings": settings, "yaml": yaml, "schema": schemars::schema_for!(Project) })))
}

/// Replace the settings with those sent, as YAML or JSON. Refused, and nothing saved, if a plan
/// would no longer compile with them.
async fn put_settings(State(state): State<AppState>, settings: String) -> Result<String, ApiError> {
    let project = state.open()?.project;
    cli::execute(&state.db, Command::ProjectPut { project, settings }).map_err(bad)
}

/// What this machine has set up for each environment: each declared secret, set or not (never its
/// value), and the database command.
async fn get_machine(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let record = state.record()?;
    let envs = record.settings.environments.iter().map(|env| {
        let path = secrets_path(&env.name);
        let (have, error) = match load_secrets(&path) {
            Ok(secrets) => (secrets, None),
            Err(e) => (Secrets::new(), Some(e)),
        };
        let secrets: Vec<Value> = env
            .secrets
            .iter()
            .map(|s| json!({ "name": s.name, "about": s.about, "ask": s.ask, "set": have.contains_key(&s.name) }))
            .collect();
        json!({ "env": env.name, "secrets": secrets, "file": path, "error": error, "database": env.database })
    });
    Ok(Json(Value::Array(envs.collect())))
}

/// The psql shortcuts this machine's shell has, by name, to offer as database commands.
async fn get_psql_commands() -> Json<Vec<String>> {
    Json(psql_commands().await)
}

/// Set a declared secret's value on this machine, or with an empty body remove it. The value is
/// never sent back.
async fn put_secret(
    State(state): State<AppState>,
    Path((env, name)): Path<(String, String)>,
    value: String,
) -> Result<StatusCode, ApiError> {
    let record = state.record()?;
    let env = record.settings.env(&env).map_err(bad)?;
    if !env.secrets.iter().any(|s| s.name == name) {
        return Err(bad(format!("{name} is not a secret of {}: declare it in the settings first", env.name)));
    }
    set_secret(&secrets_path(&env.name), &name, Some(&value)).map_err(bad)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Set env's database command on this machine, or with an empty body clear it.
async fn put_database(State(state): State<AppState>, Path(env): Path<String>, command: String) -> Result<StatusCode, ApiError> {
    let record = state.record()?;
    let env = record.settings.env(&env).map_err(bad)?;
    let mut machine = Machine::load().map_err(bad)?;
    machine.set_database(record.name(), &env.name, Some(command));
    machine.save().map_err(bad)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn env_checks(State(state): State<AppState>, Path(env): Path<String>) -> Result<Json<Value>, ApiError> {
    let record = state.record()?;
    let env = record.settings.env(&env).map_err(bad)?;
    let secrets = load_secrets(&secrets_path(&env.name)).map_err(bad)?;
    Ok(Json(json!(check_env(env, &secrets, &record.checkout).await)))
}

async fn github_checks(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let record = state.record()?;
    Ok(Json(json!(check_github(&record.checkout, record.repo.as_deref()).await)))
}

#[derive(Deserialize)]
struct ProjectQuery {
    /// Compile each flow for this environment, so the sidebar marks the ones that don't.
    env: Option<String>,
}

/// The project as the UI needs it. Plans are read at their heads on every call so new versions show at once.
async fn get_project(State(state): State<AppState>, Query(q): Query<ProjectQuery>) -> Result<Json<Value>, ApiError> {
    let record = state.record()?;
    let project = &record.settings;
    let env = q.env.as_deref().and_then(|name| project.env(name).ok());
    let mut paths: Vec<String> = state.db.read(|tx| plans::heads(tx, &project.name)).map_err(bad)?.into_iter().map(|(p, _)| p).collect();
    // Releases, then PRs, then shared checks, newest first within each, as the sidebar shows them.
    paths.sort_by(|a, b| b.cmp(a));
    let flows: Vec<Value> = paths
        .into_iter()
        .map(|path| match state.flow(&project.name, &path, env) {
            Ok(f) => json!({ "path": path, "name": f.name }),
            Err(e) => json!({ "path": path, "name": path, "error": e }),
        })
        .collect();
    Ok(Json(json!({
        "name": project.name,
        "repo": record.repo,
        "checkout": record.checkout,
        "environments": project.environments,
        "resource_kinds": project.resource_kinds,
        "merge_env": project.merge_env,
        "release_env": project.release_env,
        "flows": flows,
    })))
}

#[derive(Deserialize)]
struct FlowQuery {
    path: String,
    env: String,
}

async fn get_flow(State(state): State<AppState>, Query(q): Query<FlowQuery>) -> Result<Json<Flow>, ApiError> {
    let project = state.record()?.settings;
    state.flow(&project.name, &q.path, Some(project.env(&q.env).map_err(bad)?)).map(Json).map_err(bad)
}

#[derive(Deserialize)]
struct RunRequest {
    flow: String,
    env: String,
    /// Run only this step, using values captured by an earlier run.
    #[serde(default)]
    only: Option<usize>,
    /// Run only this section, the path of a flow that runs on its own.
    #[serde(default)]
    section: Option<String>,
    #[serde(default)]
    captured: Vars,
    /// Go on with this earlier run: redo what did not pass, keep the rest.
    #[serde(default)]
    resume: Option<String>,
    /// Answers to the secrets the environment asks for when a run starts. Never saved.
    #[serde(default)]
    answers: Secrets,
}

/// A run ready to go: its state, its file and the steps it does.
struct Prepared {
    run: Run,
    file: RunEntry,
    selected: Vec<bool>,
    progress: Progress,
}

/// A new run of flow, of every step or only one.
fn fresh(runs: &RunStore, flow: Flow, env: &Env, req: RunRequest) -> Result<Prepared, ApiError> {
    let selection = match (req.only, req.section.as_deref()) {
        (Some(_), Some(_)) => return Err(bad("pick one of only and section".into())),
        (Some(i), _) if i >= flow.steps.len() => return Err(bad(format!("{} has no step {}", flow.path, i + 1))),
        (Some(i), _) => Selection::Only(i),
        (None, Some(path)) => match flow.blocks.section_at(path) {
            Some(block) if flow.blocks.get(block).separate => Selection::Section(block),
            _ => return Err(bad(format!("{} has no section {path} that runs on its own", flow.path))),
        },
        (None, None) => Selection::All,
    };
    let selected = selection.steps(&flow);
    let id = format!("{}-{}", run::now(), &uuid::Uuid::new_v4().to_string()[..8]);
    let file = runs.create(&id);
    let run = Run {
        id,
        results: vec![StepResult::new(Status::Pending); flow.steps.len()],
        flow,
        env: env.name.clone(),
        started_at: run::now(),
        finished_at: None,
        only: req.only,
        status: Status::Running,
        captured: env.vars().into_iter().chain(req.captured).collect(),
        commit: None,
        section: req.section,
    };
    Ok(Prepared { run, file, selected, progress: Progress::default() })
}

/// An earlier run of flow, going on where it stopped. It keeps its id, so its writes send the same
/// idempotency keys as before. The environment's vars as they are now win over the saved ones.
fn resumed(runs: &RunStore, flow: Flow, env: &Env, id: &str) -> Result<Prepared, ApiError> {
    let file = runs.find(id).map_err(bad)?;
    let saved = file.load().map_err(bad)?;
    saved.check_resumable(&flow, &env.name).map_err(|e| (StatusCode::CONFLICT, e))?;
    let selected = Selection::Resume(&saved.results).steps(&flow);
    let ran = (0..flow.steps.len()).filter(|i| flow.steps[*i].gate().is_none() && saved.results[*i].ran());
    let progress = Progress::resuming(&flow, ran);
    let results =
        saved.results.into_iter().zip(&selected).map(|(r, redo)| if *redo { StepResult::new(Status::Pending) } else { r }).collect();
    let run = Run {
        id: saved.id,
        flow,
        env: env.name.clone(),
        started_at: saved.started_at,
        finished_at: None,
        only: None,
        status: Status::Running,
        results,
        captured: saved.captured.into_iter().chain(env.vars()).collect(),
        commit: None,
        section: None,
    };
    Ok(Prepared { run, file, selected, progress })
}

async fn start_run(
    State(state): State<AppState>,
    Json(mut req): Json<RunRequest>,
) -> Result<Sse<impl futures::Stream<Item = Result<Event, std::convert::Infallible>>>, ApiError> {
    let runs = state.open()?.runs;
    let record = state.record()?;
    let env = record.settings.env(&req.env).map_err(bad)?.clone();
    let flow = state.flow(record.name(), &req.flow, Some(&env)).map_err(bad)?;
    let answers = std::mem::take(&mut req.answers);
    let secrets = with_answers(load_secrets(&secrets_path(&env.name)).map_err(bad)?, answers, &env.asked()).map_err(bad)?;
    let Prepared { run, file, selected, progress } = match (req.resume.clone(), req.only) {
        (Some(_), Some(_)) => return Err(bad("pick one of only and resume".into())),
        (Some(id), None) => resumed(&runs, flow, &env, &id)?,
        (None, _) => fresh(&runs, flow, &env, req)?,
    };
    let id = run.id.clone();
    tracing::info!(flow = run.flow.path, env = env.name, "run {id}");

    let (events, rx) = mpsc::channel(64);
    let (approve_tx, approvals) = mpsc::unbounded_channel();
    {
        let mut registry = state.approvals.lock().unwrap();
        if registry.contains_key(&id) {
            return Err((StatusCode::CONFLICT, format!("run {id} is still going")));
        }
        registry.insert(id.clone(), approve_tx);
    }
    let _ = events.send(run::Event::Started { run: run.clone() }).await;
    let exec = Executor::new(env, secrets, record.settings.http_settings(), record.checkout);
    let runner = Runner { run, exec, file, events, approvals, selected, progress };
    let registry = state.approvals.clone();
    tokio::spawn(async move {
        runner.execute().await;
        registry.lock().unwrap().remove(&id);
    });

    let stream = stream::unfold(rx, |mut rx| async move {
        let event = rx.recv().await?;
        let data = serde_json::to_string(&event).unwrap_or_default();
        Some((Ok(Event::default().data(data)), rx))
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

#[derive(Deserialize)]
struct RunsQuery {
    flow: Option<String>,
    env: Option<String>,
}

/// The run history, newest first, of one flow and environment if asked.
async fn list_runs(State(state): State<AppState>, Query(q): Query<RunsQuery>) -> Result<Json<Vec<RunSummary>>, ApiError> {
    let live = state.approvals.lock().unwrap().keys().cloned().collect::<std::collections::HashSet<_>>();
    let runs = state
        .open()?
        .runs
        .list()
        .map_err(bad)?
        .into_iter()
        .filter(|r| q.flow.as_ref().is_none_or(|f| *f == r.flow) && q.env.as_ref().is_none_or(|e| *e == r.env));
    Ok(Json(runs.map(|r| RunSummary { live: live.contains(&r.id), ..r }).collect()))
}

/// One saved run, as its file has it.
async fn get_run(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let file = state.open()?.runs.find(&id).map_err(|e| (StatusCode::NOT_FOUND, e))?;
    file.read().map(Json).map_err(bad)
}

#[derive(Deserialize)]
struct Approval {
    index: usize,
    decision: Decision,
}

async fn approve(State(state): State<AppState>, Path(id): Path<String>, Json(a): Json<Approval>) -> StatusCode {
    match state.approvals.lock().unwrap().get(&id) {
        Some(tx) if tx.send((a.index, a.decision)).is_ok() => StatusCode::NO_CONTENT,
        _ => StatusCode::NOT_FOUND,
    }
}

#[derive(Deserialize)]
struct ReleaseRequest {
    /// A tag like v0.0.216. Empty means the latest release.
    #[serde(default)]
    tag: String,
}

/// gh in the service repo, as JSON.
async fn gh(repo: &std::path::Path, args: &[&str]) -> Result<Value, ApiError> {
    github::gh_json(repo, args).await.map_err(bad)
}

/// Draft releases/<tag> from the GitHub release, plus a stub for each PR that has no plan yet, as
/// new versions. Nothing is stored unless all of them compile.
async fn add_release(State(state): State<AppState>, Json(req): Json<ReleaseRequest>) -> Result<Json<Value>, ApiError> {
    let record = state.record()?;
    let project = record.name().to_string();
    let (checkout, template) = (record.checkout, record.settings.release);
    let mut args = vec!["release", "view"];
    if !req.tag.trim().is_empty() {
        args.push(req.tag.trim());
    }
    args.extend(["--json", "tagName,body,url"]);
    let release = gh(&checkout, &args).await?;
    let tag = release["tagName"].as_str().unwrap_or_default().to_string();
    let path = format!("releases/{tag}");
    let has = |path: &str| state.db.read(|tx| plans::head(tx, &project, path)).map(|h| h.is_some()).map_err(bad);
    if has(&path)? {
        return Err((StatusCode::CONFLICT, format!("{path} already exists")));
    }
    let prs = pr_numbers(release["body"].as_str().unwrap_or_default());
    let mut drafts = Vec::new();
    let mut labels = Vec::new();
    for n in &prs {
        let pr = gh(&checkout, &["pr", "view", &n.to_string(), "--json", "title,labels"]).await?;
        labels.push(pr["labels"].as_array().into_iter().flatten().filter_map(|l| l["name"].as_str().map(String::from)).collect());
        let pr_path = format!("prs/{n}");
        if !has(&pr_path)? {
            drafts.push((pr_path, pr_stub_yaml(&template, *n, pr["title"].as_str().unwrap_or_default())));
        }
    }
    let flags = template.flags_for(&labels);
    drafts.push((path.clone(), release_yaml(&template, &tag, release["url"].as_str().unwrap_or_default(), &prs, &flags).map_err(bad)?));
    state
        .db
        .write(|tx| drafts.iter().try_for_each(|(p, source)| plans::put(tx, &project, p, source, "+ release").map(|_| ())))
        .map_err(bad)?;
    tracing::info!(tag, prs = ?prs, flags = ?flags, "drafted release");
    Ok(Json(json!({ "path": path })))
}

#[derive(Deserialize)]
struct PrRequest {
    number: u64,
}

/// Draft prs/<number> from the PR on GitHub, starting from the project's PR template.
async fn add_pr(State(state): State<AppState>, Json(req): Json<PrRequest>) -> Result<Json<Value>, ApiError> {
    let record = state.record()?;
    let path = format!("prs/{}", req.number);
    if state.db.read(|tx| plans::head(tx, record.name(), &path)).map_err(bad)?.is_some() {
        return Err((StatusCode::CONFLICT, format!("{path} already exists")));
    }
    let pr = gh(&record.checkout, &["pr", "view", &req.number.to_string(), "--json", "title"]).await?;
    let source = pr_stub_yaml(&record.settings.release, req.number, pr["title"].as_str().unwrap_or_default());
    state.db.write(|tx| plans::put(tx, record.name(), &path, &source, "+ PR")).map_err(bad)?;
    tracing::info!(path, "drafted PR plan");
    Ok(Json(json!({ "path": path })))
}

#[derive(Deserialize)]
struct MergeQuery {
    flow: String,
}

/// A PR plan's pull request and whether seki can merge it, as the merge stage shows them.
struct MergeState {
    record: ProjectRecord,
    pr: github::PullRequest,
    readiness: Readiness,
}

/// The pull request of PR plan path, and how it stands against the project's merge checks.
async fn merge_state(state: &AppState, path: &str) -> Result<MergeState, ApiError> {
    let record = state.record()?;
    let env = record.settings.merge_env.clone().ok_or(bad("the project sets no merge_env".into()))?;
    let number = merge::pr_number(path).ok_or(bad(format!("{path} is not a PR plan")))?;
    let pr = github::pull_request(&record.checkout, number).await.map_err(bad)?;
    let latest =
        state.db.read(|tx| runs::of_plan(tx, record.name(), path, &env)).map_err(bad)?.into_iter().find(|r| r.saved["only"].is_null());
    let commit = latest.as_ref().and_then(|r| r.saved["commit"].as_str());
    let tested = Tested { env: &env, latest: latest.as_ref().map(|r| (r.status.as_str(), commit)) };
    let readiness = merge::readiness(&pr, &tested);
    Ok(MergeState { record, pr, readiness })
}

fn merge_json(s: &MergeState) -> Value {
    let pr = &s.pr;
    json!({
        "env": s.record.settings.merge_env,
        "pr": { "number": pr.number, "title": pr.title, "url": pr.url, "state": pr.state, "base": pr.base_ref_name, "head": pr.head_ref_oid },
        "checks": s.readiness.checks,
        "ready": s.readiness.ready,
    })
}

async fn merge_status(State(state): State<AppState>, Query(q): Query<MergeQuery>) -> Result<Json<Value>, ApiError> {
    Ok(Json(merge_json(&merge_state(&state, &q.flow).await?)))
}

/// Squash-merge a PR plan's pull request once every merge check passes, then put the checkout
/// back on the base branch. The checks are run again here, not taken from the page.
async fn merge_pr(State(state): State<AppState>, Json(q): Json<MergeQuery>) -> Result<Json<Value>, ApiError> {
    let s = merge_state(&state, &q.flow).await?;
    if !s.readiness.ready {
        return Err((StatusCode::CONFLICT, format!("#{} is not ready to merge", s.pr.number)));
    }
    let (checkout, pr) = (&s.record.checkout, &s.pr);
    let done = match github::squash_merge(checkout, pr.number, &pr.head_ref_oid).await.map_err(bad)? {
        github::Merge::Merged => {
            tracing::info!(pr = pr.number, "merged");
            let mut done = vec![format!("merged #{} into {}", pr.number, pr.base_ref_name)];
            done.extend(git::tidy_after_merge(checkout, &pr.base_ref_name, &pr.head_ref_name, &pr.head_ref_oid).await);
            done
        }
        github::Merge::Enqueued => vec![format!("#{} is in {}'s merge queue; the checkout is left as it is", pr.number, pr.base_ref_name)],
    };
    Ok(Json(json!({ "done": done })))
}

/// Run a seki command for the CLI, which cannot open the database while this server has it.
async fn command(State(state): State<AppState>, Json(req): Json<Remote>) -> Result<String, ApiError> {
    if req.db != state.db.path {
        return Err((StatusCode::CONFLICT, format!("this seki server uses {}, not {}", state.db.path.display(), req.db.display())));
    }
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || cli::execute(&db, req.command)).await.map_err(|e| bad(e.to_string()))?.map_err(bad)
}
