mod auth;
mod check;
mod cli;
mod db;
mod exec;
mod flow;
mod gate;
mod git;
mod github;
mod import;
mod machine;
mod merge;
mod plans;
mod progress;
mod project;
mod projects;
mod release;
mod report;
mod run;
mod runs;
mod secrets;
mod server;
mod setup;
mod store;
mod template;

use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt().with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"))).init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["serve"] => server::serve(None).await,
        ["serve", project] => server::serve(Some(project)).await,
        _ => cli::run(&args).await.map(|out| println!("{out}")),
    };
    if let Err(e) = result {
        eprintln!("seki: {e}");
        std::process::exit(1)
    }
}
