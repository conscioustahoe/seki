// The web UI's API: the project, its flows, runs as they go, gate decisions and drafting releases.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::http::{header, HeaderValue};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post};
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
use crate::plans::{self, Heads};
use crate::progress::Progress;
use crate::project::{Env, Project};
use crate::projects::{self, ProjectRecord};
use crate::release::{pr_numbers, pr_stub_yaml, release_yaml};
use crate::run::{self, Run, Runner, Selection, Status, StepResult};
use crate::secrets::{load_secrets, secrets_path, with_answers, Secrets};
use crate::store::{RunEntry, RunStore, RunSummary};
use crate::template::Vars;

/// Each running run's channel for decisions at its gates.
type Approvals = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<(usize, Decision)>>>>;

#[derive(Clone)]
struct AppState {
    db: Arc<Db>,
    /// The project this server shows.
    project: String,
    runs: Arc<RunStore>,
    approvals: Approvals,
}

impl AppState {
    fn record(&self) -> Result<ProjectRecord, ApiError> {
        self.db.read(|tx| projects::load(tx, &self.project)).map_err(bad)
    }

    /// The flow at path at its head version, for env.
    fn flow(&self, path: &str, env: Option<&Env>) -> Result<Flow, String> {
        self.db.read(|tx| Flow::load(&Heads::new(tx, &self.project), path, env))
    }
}

type ApiError = (StatusCode, String);

fn bad(e: String) -> ApiError {
    (StatusCode::BAD_REQUEST, e)
}

/// Serve the UI for a project in the database until stopped.
pub async fn serve(project: &str) -> Result<(), String> {
    let db = Arc::new(Db::open(&Db::default_path())?);
    let record = db.read(|tx| projects::load(tx, project))?;
    for env in &record.settings.environments {
        let path = secrets_path(&env.name);
        let secrets = load_secrets(&path)?;
        tracing::info!(env = env.name, protected = env.protected, secrets = ?secrets.keys().collect::<Vec<_>>(), "{}", path.display());
    }
    tracing::info!("{project} from {}", db.path.display());

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let runs = Arc::new(RunStore::new(db.clone(), project));
    let state = AppState { db, project: project.to_string(), runs, approvals: Approvals::default() };

    let app = Router::new()
        .route("/api/project", get(get_project))
        .route("/api/flow", get(get_flow))
        .route("/api/settings", get(get_settings).put(put_settings))
        .route("/api/releases", post(add_release))
        .route("/api/prs", post(add_pr))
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

/// The project's settings as YAML, for the settings page to edit.
async fn get_settings(State(state): State<AppState>) -> Result<String, ApiError> {
    cli::execute(&state.db, Command::ProjectGet { project: state.project.clone() }).map_err(bad)
}

/// Replace the project's settings with the YAML sent. Refused, and nothing saved, if a plan would
/// no longer compile with them.
async fn put_settings(State(state): State<AppState>, settings: String) -> Result<String, ApiError> {
    cli::execute(&state.db, Command::ProjectPut { project: state.project.clone(), settings }).map_err(bad)
}

#[derive(Deserialize)]
struct ProjectQuery {
    /// Count each flow's steps as they run on this environment.
    env: Option<String>,
}

/// The project as the UI needs it. Plans are read at their heads on every call so new versions show at once.
async fn get_project(State(state): State<AppState>, Query(q): Query<ProjectQuery>) -> Result<Json<Value>, ApiError> {
    let project = state.record()?.settings;
    let env = q.env.as_deref().and_then(|name| project.env(name).ok());
    let mut paths: Vec<String> = state.db.read(|tx| plans::heads(tx, &state.project)).map_err(bad)?.into_iter().map(|(p, _)| p).collect();
    // Releases, then PRs, then shared checks, newest first within each, as the sidebar shows them.
    paths.sort_by(|a, b| b.cmp(a));
    let flows: Vec<Value> = paths
        .into_iter()
        .map(|path| match state.flow(&path, env) {
            Ok(f) => json!({ "path": path, "name": f.name, "steps": f.steps.len() }),
            Err(e) => json!({ "path": path, "name": path, "error": e }),
        })
        .collect();
    Ok(Json(json!({
        "name": project.name,
        "environments": project.environments,
        "resource_kinds": project.resource_kinds,
        "flows": flows,
        "secrets": secret_names(&project),
    })))
}

/// For each environment, the names of the secrets this machine has for it, or why they cannot be read.
/// Values never leave seki.
fn secret_names(project: &Project) -> Value {
    let names = project.environments.iter().map(|env| {
        let path = secrets_path(&env.name);
        let names = match load_secrets(&path) {
            Ok(secrets) => json!({ "file": path, "names": secrets.keys().collect::<Vec<_>>() }),
            Err(e) => json!({ "file": path, "error": e }),
        };
        (env.name.clone(), names)
    });
    Value::Object(names.collect())
}

#[derive(Deserialize)]
struct FlowQuery {
    path: String,
    env: String,
}

async fn get_flow(State(state): State<AppState>, Query(q): Query<FlowQuery>) -> Result<Json<Flow>, ApiError> {
    let project = state.record()?.settings;
    state.flow(&q.path, Some(project.env(&q.env).map_err(bad)?)).map(Json).map_err(bad)
}

#[derive(Deserialize)]
struct RunRequest {
    flow: String,
    env: String,
    /// Run only this step, using values captured by an earlier run.
    #[serde(default)]
    only: Option<usize>,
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
fn fresh(state: &AppState, flow: Flow, env: &Env, req: RunRequest) -> Result<Prepared, ApiError> {
    let selection = match req.only {
        Some(i) if i >= flow.steps.len() => return Err(bad(format!("{} has no step {}", flow.path, i + 1))),
        Some(i) => Selection::Only(i),
        None => Selection::All,
    };
    let selected = selection.steps(&flow);
    let id = format!("{}-{}", run::now(), &uuid::Uuid::new_v4().to_string()[..8]);
    let file = state.runs.create(&id);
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
    };
    Ok(Prepared { run, file, selected, progress: Progress::default() })
}

/// An earlier run of flow, going on where it stopped. It keeps its id, so its writes send the same
/// idempotency keys as before. The environment's vars as they are now win over the saved ones.
fn resumed(state: &AppState, flow: Flow, env: &Env, id: &str) -> Result<Prepared, ApiError> {
    let file = state.runs.find(id).map_err(bad)?;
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
    };
    Ok(Prepared { run, file, selected, progress })
}

async fn start_run(
    State(state): State<AppState>,
    Json(mut req): Json<RunRequest>,
) -> Result<Sse<impl futures::Stream<Item = Result<Event, std::convert::Infallible>>>, ApiError> {
    let record = state.record()?;
    let env = record.settings.env(&req.env).map_err(bad)?.clone();
    let flow = state.flow(&req.flow, Some(&env)).map_err(bad)?;
    let answers = std::mem::take(&mut req.answers);
    let secrets = with_answers(load_secrets(&secrets_path(&env.name)).map_err(bad)?, answers, &env.ask).map_err(bad)?;
    let Prepared { run, file, selected, progress } = match (req.resume.clone(), req.only) {
        (Some(_), Some(_)) => return Err(bad("pick one of only and resume".into())),
        (Some(id), None) => resumed(&state, flow, &env, &id)?,
        (None, _) => fresh(&state, flow, &env, req)?,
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
        .runs
        .list()
        .map_err(bad)?
        .into_iter()
        .filter(|r| q.flow.as_ref().is_none_or(|f| *f == r.flow) && q.env.as_ref().is_none_or(|e| *e == r.env));
    Ok(Json(runs.map(|r| RunSummary { live: live.contains(&r.id), ..r }).collect()))
}

/// One saved run, as its file has it.
async fn get_run(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let file = state.runs.find(&id).map_err(|e| (StatusCode::NOT_FOUND, e))?;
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
    let out = tokio::process::Command::new("gh").args(args).current_dir(repo).output().await.map_err(|e| bad(format!("gh: {e}")))?;
    if !out.status.success() {
        return Err(bad(format!("gh {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim())));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| bad(format!("gh output: {e}")))
}

/// Draft releases/<tag> from the GitHub release, plus a stub for each PR that has no plan yet, as
/// new versions. Nothing is stored unless all of them compile.
async fn add_release(State(state): State<AppState>, Json(req): Json<ReleaseRequest>) -> Result<Json<Value>, ApiError> {
    let record = state.record()?;
    let (checkout, template) = (record.checkout, record.settings.release);
    let mut args = vec!["release", "view"];
    if !req.tag.trim().is_empty() {
        args.push(req.tag.trim());
    }
    args.extend(["--json", "tagName,body,url"]);
    let release = gh(&checkout, &args).await?;
    let tag = release["tagName"].as_str().unwrap_or_default().to_string();
    let path = format!("releases/{tag}");
    let has = |path: &str| state.db.read(|tx| plans::head(tx, &state.project, path)).map(|h| h.is_some()).map_err(bad);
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
        .write(|tx| drafts.iter().try_for_each(|(p, source)| plans::put(tx, &state.project, p, source, "+ release").map(|_| ())))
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
    if state.db.read(|tx| plans::head(tx, &state.project, &path)).map_err(bad)?.is_some() {
        return Err((StatusCode::CONFLICT, format!("{path} already exists")));
    }
    let pr = gh(&record.checkout, &["pr", "view", &req.number.to_string(), "--json", "title"]).await?;
    let source = pr_stub_yaml(&record.settings.release, req.number, pr["title"].as_str().unwrap_or_default());
    state.db.write(|tx| plans::put(tx, &state.project, &path, &source, "+ PR")).map_err(bad)?;
    tracing::info!(path, "drafted PR plan");
    Ok(Json(json!({ "path": path })))
}

/// Run a seki command for the CLI, which cannot open the database while this server has it.
async fn command(State(state): State<AppState>, Json(req): Json<Remote>) -> Result<String, ApiError> {
    if req.db != state.db.path {
        return Err((StatusCode::CONFLICT, format!("this seki server uses {}, not {}", state.db.path.display(), req.db.display())));
    }
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || cli::execute(&db, req.command)).await.map_err(|e| bad(e.to_string()))?.map_err(bad)
}
