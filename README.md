# Seki

関 (checkpoint). Seki runs a service's release and PR plans step by step against one environment, and keeps a record of every run.

## Run

Bring a service repo's `seki/` folder and its runs into seki's database once, then serve it:

```bash
cargo run -- import <path to a service repo>
cargo run -- serve <project>
```

Then open http://127.0.0.1:5656 (set `SEKI_PORT` for another port). `cargo run -- help` lists the other commands. The database is `~/.local/share/seki/seki.redb`; set `SEKI_DB` for another file.

## Docs

- [Design and implementation plan](docs/design/seki-plans.md): where seki is going and in what order.
- [How seki works today](docs/reference.md): the flow language, secrets, gates, runs, cleanup and resume.

## Test

```bash
cargo test
cargo clippy --all-targets
cargo fmt --check
```
