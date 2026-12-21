# Seki plans: stored, reviewed once, run through

*Design doc · draft for review · 11 Dec 2026, updated 13 Dec with setup and settings*

Claude writes a plan; seki checks that every step can run without anyone deciding anything, freezes it, and shows it as a brief a person can read in a few minutes. One approval, one click, and the run goes to the end. Everything seki knows lives in one embedded database, so it serves any repository and survives crashes, restarts and checkouts.

- **One database, many repos.** Projects, environments, profiles, plan versions, reviews and run journals in one `redb` file. No `seki/` folder in service repos.
- **Review once, run through.** Per-write gates go away. A person reviews the exact plan version once, in a plain-language brief, and the run doesn't stop.
- **Runs are a journal.** Seki records each step before it acts. A crash, a restart or a failure always resumes the same way, never twice for the same write.

**Where it stands, 13 Dec:** phases 1–3 are built: plans and runs in the database, nothing service-specific in seki, and setup and settings in the UI. Next is phase 4, the journal.

![Plan lifecycle](seki-plans-lifecycle.svg)

*Seki's path is teal and the one place that changes environments is claret. Only a frozen, reviewed version can run. If anything changes after review, only the difference goes back to the person.*

## The problem: today's plan has no single moment of review

Seki splits the work cleanly: a language model writes the plan, and seki carries it out. That split only holds if the plan is complete before it runs, which means saying for every step what success is, what failure does, and what happens on a retry. Today several things leak:

- **Plans live inside one repo.** An untracked `seki/` folder in the service repo holds the plans, so seki serves one repository, keeps no history, and a `git clean` deletes it. It stays untracked only because a plan checks out tags partway through a run.
- **Plans change under runs.** A run reads live files. Edit a shared check and every release that uses it changes. A resume refuses once the steps differ.
- **Gates interrupt instead of inform.** On prod, `gates: step` asks before every write, in the middle of a run, one write at a time. Ten prompts teach people to click Approve without reading. The plan is never read as a whole.
- **Runs aren't durable.** Each run is one JSON file, rewritten on every change. If seki stops mid-step, the run is cut off with no record of whether the write reached the server.
- **Executability is found out at run time.** A misspelled capture, a missing secret or an expired token turns up at step 9 on prod.

### Goals

- A plan, once compiled, is a closed program: every input, success test, failure path, retry and cleanup is decided before it runs.
- A person reads the whole plan once, with little friction, then the run finishes without asking anything.
- Plans, history and settings live in seki, not in service repos, and seki serves more than one repo.
- Any interruption resumes deterministically, and no write happens twice by accident.
- Still one binary, no service to run, no C or C++ build dependency.

### Non-goals

- A language model inside seki. Seki stays fully deterministic; Claude only talks to it through its CLI and API.
- Detailed design of connections, post-deploy checks, drafting and packaging. They are listed in the plan (phases 6–9) and get designed when they come up.
- A hosted, multi-user seki. One person, one machine, one database file.

## Plan lifecycle

| Term | Meaning | Was |
|---|---|---|
| **Project** | A service repo seki works on (`owner/shop`), with its environments and drafting guide. | `project.yaml` |
| **Plan** | What runs: a release (`releases/v0.0.217`) or a PR (`prs/2060`). | `releases/`, `prs/` |
| **Check** | A shared piece plans use: deploy, health, run-key, postproduction. | `common/` |
| **Version** | An immutable copy of a plan's source, named by the hash of its source plus the versions of every check it uses. | none |
| **Compiled plan** | A version expanded for one environment: checks inlined, envs filtered, needs linked, every template checked. | built at each load |
| **Review** | One person's approval of one compiled plan, bound to everything it depends on. | per-step gates |
| **Run** | One execution of one compiled plan, stored as an append-only journal. | run JSON file |

Plan paths keep the folder names: `releases/v0.0.217`, `prs/2060`, `common/health`.

**Put.** Claude sends source with `seki plan put`. Seki compiles it for every environment the project has. If anything fails, nothing is stored and the reply lists each problem by step and field, so Claude can fix it and put again. If it passes, the result is a new version and the plan's head moves to it.

**Freeze.** A version records the exact version of every check it used. Editing `common/health` later makes new versions of the plans that use it; it never changes a version already reviewed or a run already started.

**Promote.** The same version runs on local, then staging, then prod. The prod brief shows how that exact version did on staging. A project can require that (`rehearse_on: staging`).

## The step contract: what makes a plan runnable without anyone deciding

Seven questions get an answer for every step at compile time, from the step itself or from a default:

| Question | Field | Default |
|---|---|---|
| What does it do? | `http` · `sql` · `run` · `workflow` · `report` · `hold` | required |
| What does it need? | `{{name}}` from vars, params, earlier captures, or built-ins (`run_key`) | each one must resolve |
| What counts as success? | `expect` | 2xx / exit 0 / workflow success; writes must say it outright |
| How long may it take? | `timeout` | http 60s · sql 60s · run 30m · workflow 60m, all capped |
| Can it be repeated safely? | write class (below) | from kind; `run` must declare `idempotent:` on protected envs |
| What if it fails? | `on_fail: stop_run \| skip_section \| continue`, reads may add `retry: {times, every}` | `skip_section`; `stop_run` in a `required` check |
| What undoes it? | `finally` with `when` / `unless` | nothing |

### Write classes

The class decides what seki does when a step's outcome is unknown: the request went out but no answer came back, or seki stopped mid-step.

| Class | Steps | Outcome unknown |
|---|---|---|
| read | GET, `sql` (read-only transaction), `hold` | Do it again. |
| keyed | http writes with `Idempotency-Key: seki-<run>-<step>` | Send again with the same key; the server returns the first result. |
| correlated | `workflow` dispatch | Look for the run it started before dispatching again: a `seki_key` input when the workflow takes one, else the dispatch time, actor and inputs written in the journal. |
| declared | `run` with `idempotent: true` (`make migrate`, `git checkout`) | Run again. |
| unsafe | any other write | Run its `verify:` read if it has one; with no `verify:`, this is one of the three things that can stop a run. |

### Outcomes

| Outcome | Meaning | Seki then |
|---|---|---|
| pass | Ran, every expectation met. | Records captures, goes on. |
| fail | Ran, an expectation not met. | Applies `on_fail`. |
| error | Couldn't run: refused connection, DNS, auth rejected before the request. | Reads: `retry`, then `on_fail`. Writes: nothing was sent, so `on_fail`. |
| unknown | A write went out with no answer, or seki stopped mid-step. | Resolves by write class, then pass or fail. |
| skipped | A capture it needs was never made, or its section stopped. | Shows why; its cleanup is skipped too. |

### What compile rejects

- Unknown kinds or fields, include cycles, and duplicate step ids within a plan.
- A `{{name}}` that nothing provides, or a capture used before the step that makes it.
- A write with no explicit `expect`, or a timeout above the cap.
- On a protected environment: a `run` without `idempotent:`, or an `unsafe` write without `verify:` (a warning everywhere else).
- A `finally` step that uses a capture its plan never makes, and a step that ends up with no environment.
- A secret the plan names that the environment doesn't define. Preflight then checks that it actually has a value.

## Review once: the plan brief

Per-write gates are replaced by one review, and the review is made easy to do properly. The brief is generated from the compiled plan alone, so two people see the same text for the same version. It is built so that reading it takes minutes, not a scroll through YAML:

- **Changes first.** The top shows how much the run will change: writes by kind, the environment, what stops it, and what cleans up. Each write is one sentence with its real values filled in. Reads fold into one line per section.
- **Only what's new.** Each section is compared with the last version someone approved for this project. Unchanged checks are marked "same as reviewed 9 Dec" and folded, but can still be opened.
- **Failure paths shown inline.** Under each write: what happens if it fails, and the cleanup that would run.
- **Evidence.** How this version did on its rehearsal environment, and how long the last runs took.
- **Reading tracked, not gated by forms.** A section counts as read once it has been opened or scrolled past. Approve unlocks when every section with a write has been read. <kbd>j</kbd>/<kbd>k</kbd> move, <kbd>Space</kbd> opens.
- **Nothing to review when nothing writes.** A plan with no writes runs on any environment without a review.

**What the brief looks like** (sample: PR 2060 and its steps are made up to show the layout)

> **Release 2.17 on prod** · version a3f9c1 · drafted 10:42 · rehearsed on staging: passed, 14 min
>
> **6** changes on prod · **3** GitHub workflows · **1** section can stop the run: Deploy · **1** cleanup: revoke run key
>
> ✓ **Deploy** · same as reviewed 9 Dec · 3 changes
> - *workflow* Upgrade the prod database to `v0.0.217` with `db-migrate.yml`. Success: the workflow run passes. Safe to repeat (correlated). If it fails: the run stops; nothing else is deployed.
> - *workflow* Deploy API and worker `v0.0.217` with `deploy-custom.yml`. If it fails: the run stops.
>
> ○ **PR 2060: customer nicknames** · new · 2 changes · 4 reads
> - *POST* Create a customer nicknamed `seki-{{run_key}}` at `/api/customers/`. Success: 201 and `data.nickname` equals what was sent. If it fails: skip the rest of this PR, go on with Postproduction. Undone by: DELETE `/api/customers/{{customer_id}}`
> - *reads* GET the customer, check `customers.nickname` in SQL, list customers, filter by nickname.
>
> ○ **Report to #release** · 1 change
> - *slack* Post the report once every earlier section passes. Text edited at review, captures filled in at the end.
>
> 1 of 3 sections with writes read · **[Approve and run]** unlocks at 3 of 3

*Sample content: PR 2060 and its steps are made up to show the layout.*

## Run through: what happens after Approve

1. **Ask.** Secrets the environment asks for at each run (the prod `USER_TOKEN`) go into the same dialog as Approve.
1. **Preflight.** Before anything is written to the journal, seki checks only what this plan uses: `gh` can dispatch the named workflows, psql connects, every secret has a value, a token won't expire before the run is expected to end (its JWT `exp` against past run time plus a margin), the environment isn't locked by another run, and the review still matches (below). If any check fails, nothing has run.
1. **Run.** No gates. Every outcome follows the plan's own `on_fail`. Cleanup runs as declared, and cleanup writes were in the brief. A desktop notification says when the run ends, and how.

> **Only three things can stop a run partway:** a `hold` step that the person saw in the brief and left in; an `unsafe` write whose outcome is unknown and that has no `verify:`; and the person pressing Pause or Stop. Stop runs the cleanup due so far. Anything else that goes wrong is a failure, and failures follow the plan.

**Holds.** `approve:` becomes `hold:`, for checks a person has to make by eye (a dashboard before prod traffic). The linter flags any hold that only asks permission for the next write, since the review already covers that.

**Resume.** A failed or cut-off run resumes on the same version. Passed steps keep their captures. Steps whose outcome was unknown are settled by their write class. The resume reuses the review if it is still valid. Otherwise the brief shows only the steps the resume will do. Steps that capture secrets run again, as they do today, because secrets are never stored.

### Merge: a PR plan ends in its pull request

A PR plan's board ends in a **Merge** stage, after Cleanup, when the project sets `merge_env` (the environment the PR must pass on, e.g. `local`). The stage shows four checks, from seki's runs and from GitHub through `gh`:

| Check | Passes when |
|---|---|
| Tested | The plan's latest full run on `merge_env` passed, and the checkout was at the PR's current head when it ended. Each run records that commit; a push after the run means running it again. |
| Approved | GitHub's review decision is approved. |
| CI | Every check on the PR has passed (skipped and neutral count as passed); none is still running. |
| Mergeable | The PR is open, not a draft, and GitHub says it merges cleanly into its base. |

When all four pass, **Squash and merge** is enabled. Seki checks them again on the server, then squash-merges through GitHub's asynchronous merge API (the one stacked PRs need) with the tested head as `sha`, so a commit pushed after the checks cancels the merge. It waits up to two minutes for the merge to end; a base branch with a merge queue takes the PR into the queue instead. It then checks out the base branch, pulls it, and deletes the PR branch's local copy if it is at the merged commit. GitHub deletes the remote branch on its own, where the repo is set up to.

### Releases open on the release environment

A project's `release_env` (e.g. `prod`) is the environment a release plan opens on when it is picked in the sidebar, so its board shows what will run there. Other plans keep the environment picked last. A section whose flow names no `stage` joins the column of the section before it, instead of a column of its own.

**Stages that run on their own.** A section whose flow sets `separate: true` is never part of run all: publishing a release can happen days before it is deployed. Such stages show first, above the run bar, each card with its own ▶; a run of one is kept as that card's latest run and does not replace the run on screen. Under `gates: plan` each gets its own section gate, and the plan gate covers only run all's writes. A `run` step marked `reads: true` (e.g. `gh release view`) is not a write and asks no approval.

**The plan page, top to bottom, in the order things happen:** the title (name and file); the stages that run on their own; the run bar (run all, which run is shown, and what a run asks for, like a pasted session token); the board; then, for a PR plan, Merge.

### What a review is bound to

An approval names the compiled plan's hash, the environment's config hash, the commit each tag and PR head pointed at, the reviewer, the time, and which sections were read. It stops being valid when:

| Change | Effect |
|---|---|
| Plan or one of its checks edited | New version; brief shows only the diff against the approved one. |
| Environment config changed (base URL, vars, connections) | Re-review the affected steps. |
| Tag moved, or a PR's head changed | Preflight refuses and shows old and new commit. |
| Older than the env's `review_ttl` (prod: 24h) | Re-approve; nothing to reread if nothing changed. |

## Storage: one redb file

**Decision:** [redb](https://github.com/cberner/redb), an embedded key-value store in pure Rust. It gives ACID transactions in a single file, survives crashes without a recovery step, and holds a file lock so two seki processes never write the same database. There is nothing to run or tune, and nothing breaks the single-binary build. Seki's data is a few megabytes, read by key and by prefix, which is what redb does well.

**Where:** `$XDG_DATA_HOME/seki/seki.redb`, by default `~/.local/share/seki/seki.redb`. `SEKI_DB` points a dev build at another file.

**Encoding:** keys are tuples of strings and integers. Values are JSON (serde), so a dump is readable and new fields get serde defaults. `meta.schema_version` plus a migration per version runs at open, after a copy of the file is written next to it.

| Table | Key | Value |
|---|---|---|
| `meta` | name | schema version, created |
| `profiles` | name | GitHub login, chosen envs, notification settings |
| `projects` | slug | repo, local checkout, settings (project.yaml: environments, API key header, release flags), drafting guide (was `seki/CLAUDE.md`) |
| `envs` | (project, env) | phase 6, when environments get connections. Until then they live in the project's settings: base URL, protected, gates, vars, declared secrets, resources |
| `connections` | id | kind (postgres · kube · temporal · aws · docker), settings, secret names |
| `plans` | (project, path) | head version, kind (release · pr · check), tag or PR number, updated |
| `versions` | version id | project, path, source YAML, parent, check versions used, author, created |
| `reviews` | (version, env, at) | compiled hash, env hash, ref commits, reviewer, sections read, expires |
| `runs` | run id | project, path, version, env, review, compiled plan, status, started, finished |
| `events` | (run id, seq) | the journal, see below |
| `runs_by_plan` | (project, path, env, started, run id) | empty: index for history |
| `env_locks` | (project, env) | the run holding it |

### The journal

Events: `created`, `preflight`, `step_started {step, attempt, key, at}`, `dispatched {workflow run id}`, `step_finished {outcome, output, captures}`, `hold_decided`, `paused`, `resumed`, `stopped`, `finished`. The run's state is these events folded in order. One rule makes resume deterministic:

> **Write ahead.** `step_started` is committed before the side effect, and `dispatched` as soon as an external id is known. On startup, a run whose last step has `started` but no `finished` has that step's outcome unknown. A run waiting at a hold just waits again: nothing was in flight. If the commit fails (disk full, say), the step never starts.

Secret values never reach the database: output is redacted before it is written, as today. One seki process owns the file. The CLI talks to it over `127.0.0.1:5656`, and opens the file itself only when no server is running.

## Claude's interface

```text
seki serve                                 # the UI; with no project yet, it sets one up
seki new ~/Workspace/shop                  # an empty project, from the CLI
seki import ~/Workspace/shop               # once: the repo's seki/ folder and runs
seki project get shop                      # settings: environments, release flags
seki project put shop < project.yaml       # replace them; every plan must still compile
seki plan list shop
seki plan get shop releases/v0.0.216       # source of a head, or --version ID
seki plan put shop releases/v0.0.217 < plan.yaml # compile, then store a new version
seki plan versions shop releases/v0.0.217
seki runs shop releases/v0.0.217 staging   # history, newest first
seki export shop ./seki-backup             # the YAML tree, for backup or to go back
```

Built in phase 1. Still to come: `seki guide shop` (the drafting rules, read before writing a plan), `seki plan brief` (phase 5), and errors as JSON.

Claude can start runs on unprotected environments when the user asks. Only a person in the seki UI can approve a review for a protected environment.

### Secrets: seki's built-in store

**Decision:** seki sets this up itself, and you set up nothing. On first run it creates a random key and keeps it on this Mac only: in the Secure Enclave, or as a keychain item marked this-device-only. Neither ever syncs to iCloud or other devices, and neither is restored from a backup. Secrets are stored in a `secrets` table, encrypted under that key (XChaCha20-Poly1305). You paste each secret once in seki's settings. There is one key, so there is one keychain prompt, not one per secret each time `cargo build` changes the binary. Secrets asked for per run are never stored. This replaces `~/.config/seki/.env.*`, which import reads once.

Until this lands (phase 6), the settings page's **This machine** tab sets each declared secret in `~/.config/seki/.env.<env>` (mode 600) and never shows a value again.

## Seki stays generic

**Rule:** seki's code knows how to run steps, not what any service is. Routes, cookie names, secret names, domain objects, workflow names and release shapes belong to a project's settings and plans in the database. A project's guide and import carry them. Service-specific names in this doc are a sample project's config, used as examples.

| Built in today | Where | Becomes |
|---|---|---|
| The first service's login: its route, session cookie, token claim and secret names | `src/exec.rs` | An auth profile in project settings |
| The first service's release: its deploy and wrap-up checks, revoking the run's key | `src/release.rs` | The project's release template |
| The first service's resource kinds | `src/project.rs`, `ui/app.js` | Free-form kinds, display names in settings |
| `Idempotency-Key`, `X-API-Key` defaults | `src/exec.rs`, `src/project.rs` | Project settings with those defaults |
| The first service's domain words in examples | README, tests | A made-up sample service |

A sample project's settings, as built in phase 2:

```text
api_key_header: X-API-Key                              # the default
auth:
  user:
    paste: {secret: USER_TOKEN, cookie: sid, claims: {token_use: id}}
    login: {path: /api/login, body: {email: "${USER_EMAIL}", password: "${USER_PASSWORD}"}}
release:
  flags: {migration: [db-migration]}
  steps: [{use: common/deploy, with: {tag: "{{tag}}", migration: "{{migration}}"}}, common/health, common/run-key, common/local-e2e, prs, common/postproduction, common/announce]
  finally:
    - {name: revoke this run's API key, http: {method: DELETE, path: "/api/keys/{{run_key_id}}", auth: user}, envs: [prod]}
  pr: {stage: PR checks, include: [common/health]}
resource_kinds: {account: Accounts, key: API keys, customer: Customers}
```

So seki's code and README hold nothing specific to any one service, and a project moves between machines as an export.

## Edge cases

| Case | What seki does |
|---|---|
| Seki crashes or the laptop sleeps during a workflow | The workflow keeps going on GitHub. On restart seki finds the run id in `dispatched`, reattaches, and counts the timeout from `step_started.at`. |
| Dispatch was sent, run id never seen | Correlated lookup by `seki_key`, or by time, actor and inputs. Exactly one match: attach. Several: fail with the links, so nothing is guessed. None after the window: dispatch again. |
| Someone else dispatches the same workflow at the same time | Matching by `seki_key` sorts it out. Without one, matching on the inputs and actor avoids picking up their run. |
| POST sent, connection dropped | Keyed: resend with the same key. Unsafe without `verify:`: stop and ask (one of the three stops). |
| Two runs on prod at once | The second's preflight fails on `env_locks`. The lock is released at finish and when seki starts up, since only one process owns the file. |
| Plan edited while its run is going | The run keeps its compiled plan. The edit is a new version. |
| Prod token expires mid-run | Preflight refuses a token that would expire before the run ends. Plans make a run key early (`common/run-key`) and use it after that. |
| A shared check changes after the release was approved | The release's approved version still uses the old check. The new head shows "common/deploy changed" as the only diff. |
| A second seki process from a worktree | redb's lock refuses it, with a message to set `SEKI_DB`. |
| Failure in a section with cleanup | Its `finally` runs and the run goes on or stops per `on_fail`. No prompt either way. |
| Read-only plan on prod | No review needed. Preflight still runs. |
| Database file lost | Restore from the copy kept before each migration, or from `seki export`. Runs that were going are gone, and their environments are not locked. |

## Implementation plan

This doc is the plan of record. It replaces an earlier issue list and the list of ideas drafted on 11 Dec. Each item says where it came from. Phases run in order. Items within a phase are independent.

### Phase 1: Store

Built, except the switch-over: no real project has run from the database yet, so the first row is not done.

| Work | Done when | From |
|---|---|---|
| **Database and import.** redb with projects, plans, versions and runs; environments stay in the project's settings. `seki import ~/Workspace/shop` reads `seki/` once: flows become plan versions, and run JSON becomes runs. The UI reads from the database. | A release runs with the service repo's `seki/` removed. | this doc |
| **Plans as versions.** `plan get/put/list/versions`, `project get/put`, `export`, every saved version kept. `plan brief` moved to phase 5. This replaces putting the flows under version control. | Editing a check makes new versions; old ones stay readable. | idea: flows under version control |
| **Migration steps only when a release has a migration.** Steps get `if:`, decided at compile time from params. The drafter sets each flag in the project's `release.flags` from PR labels, e.g. `migration` from `db-migration`. The brief shows only the steps that will run. | A release with no labelled PR has no migration steps, in the brief or the run. | backlog |

### Phase 2: Keep seki generic

Built. A service's login, release template and resource kinds are its project settings; a guard test keeps service words out of `src/`, `ui/` and the README.

| Work | Done when | From |
|---|---|---|
| **Auth profiles.** Replace the built-in login with named profiles in project settings: a key in a header, a login request that returns a cookie or token, or a pasted token. JWT checks become generic: `exp` always, plus whatever claims the profile asks for. Its secrets become ordinary secret names in the project's settings. | `src/exec.rs` names no route, cookie or secret. Signed-in steps work from config alone. | generic review, 11 Dec |
| **Release template.** What a drafted release contains and in what order (deploy, the PRs, postproduction), plus its `finally` (revoke the run key), comes from project settings, not `src/release.rs`. | `src/release.rs` names no check and no route. Changing the template changes the next draft. | idea: stage order; generic review |
| **Resource kinds as data.** A resource's `kind` is any string. Project settings may give display names and order. The UI groups by whatever kinds a project uses. | No `ResourceKind` enum in `src/project.rs`, and no kind list in `ui/app.js`. | generic review |
| **Small hardcoded names.** The idempotency header (default `Idempotency-Key`) and the API key header become project settings with defaults. | Both set per project. | generic review |
| **Neutral examples and tests.** README and test fixtures use a made-up sample service instead of the first service's domain. A service's own examples go in its project guide. | A guard test greps `src/`, `ui/` and the README for service words and finds none. | generic review |

### Phase 3: Setup and settings

Built 13 Dec.

Decided 13 Dec, after starting a project from empty showed that seki had no idea of setting one up. Settings were one YAML block that mixed what the team shares with what only exists on one machine, and some setup lived nowhere seki could see: secret values in hand-edited env files, psql commands that load a person's shell aliases, the `gh` login. So seki could not say what was configured or missing.

Setup has three layers, plus the tools seki relies on:

| Layer | For | Lives in | Examples |
|---|---|---|---|
| Project | the team | seki's database | name, repo, environments (URL, protected, gates), the secrets each needs (names only), sign-ins, release template |
| Machine | one person | `~/.config/seki/`, never shared | secret values, each environment's database command |
| Run | one run | memory | a token pasted when a run starts |
| Tools | — | checked, not configured | `gh` login, the API, the database command |

| Work | Done when | From |
|---|---|---|
| **First-run setup.** `seki serve` with no project opens a New project screen: the repo folder, a name (the folder's, suggested), and the GitHub repo found from its remote. `seki new <repo>` stays for the CLI. | A fresh seki reaches an empty project from the UI, with nothing named behind the person's back. | 13 Dec review |
| **Settings as a form.** Generated from the settings' JSON Schema, which comes from seki's Rust types and their doc comments, so a new setting shows up without UI work and the form never drifts. Free-form values (release steps, request bodies) are small YAML boxes. The whole settings stay editable as YAML. Saving still refuses settings any plan would not compile with. | Every setting can be seen with its default and help, and changed, without writing YAML. | 13 Dec review |
| **Declared secrets.** Each environment lists the secrets it needs, by name with what each is for, and whether it is asked when a run starts (this replaces `ask:`). Seki stays generic: a kubeconfig path or a Temporal key is just a declared secret. | Teammates see the same list of what an environment needs. | 13 Dec review |
| **Machine settings.** Per environment: each declared secret shown as set, missing or asked at run, with a field to set it; values are written to the machine and never sent back to the page. The database command moves here from project settings. Until the secrets store (phase 6) lands, values go in `~/.config/seki/.env.<env>`, mode 600. | No file needs editing by hand to run on an environment. | 13 Dec review |
| **Checks.** One button per environment: the API answers, declared secrets are set, the database command connects; and once for the project, `gh` is signed in and sees the repo. Each failure says how to fix it. | A missing or broken piece shows up before a run, not in the middle of one. | 13 Dec review |
| **Empty states.** No environments: the picker and the main view point to settings. No plans: they point to + PR and + release. | Nothing on screen is blank or unexplained. | 13 Dec review |

### Phase 4: Journal

| Work | Done when | From |
|---|---|---|
| **Durable runs.** Events, write-ahead, unknown outcomes settled by write class, reattaching after a restart, environment locks, timeouts. | Acceptance criteria 4, 5 and 8 pass. | this doc |

### Phase 5: Review once, run through

| Work | Done when | From |
|---|---|---|
| **Brief, review binding, preflight, holds.** Step contract checks in compile. `gates:` is retired: `plan` and `step` both become a required review. | Acceptance criteria 6 and 7 pass. | this doc |
| **Release report to Slack.** Posting the report to #release is a step of the run. The text is drafted and editable in the brief and needs approval, and each PR's line says briefly how it was tested. Approving posts it at the end; leaving it out posts nothing. Whether editing happens at review or at a hold is open question 2. | The report posts only text the person approved. | backlog |
| **Desktop notifications.** When a run ends or fails, and when it reaches a hold. | A notification appears with the run open in a click. | idea: gate notification |

### Phase 6: Connections and secrets store

| Work | Done when | From |
|---|---|---|
| **Connections beyond the basics.** Phase 3 gives settings, declared secrets and checks for the API, database command and `gh`. This adds Temporal, Kubernetes and GitHub Actions connections to the same page. | Every connection an environment uses can be set and tested in the UI. | backlog |
| **Postgres connection profiles.** They replace the psql aliases. Seki stores host, port, database and user, keeps the password with the other secrets, and runs psql itself. It can import an existing alias read-only, never edits `~/.zshrc`, and the UI helps create a profile when none exists. | `sql` steps on staging and prod run with no alias. | idea: Postgres profiles |
| **Read-only Postgres user for `sql` steps.** The staging and prod profiles connect as a read-only role, on top of the read-only transaction seki already uses. | A write in a `sql` step is refused by the database itself. | backlog |
| **Deeper setup checks.** Phase 3 checks the API, declared secrets, the database command and the `gh` sign-in. This adds, still with no language model: that `gh` can dispatch workflows on the service repo; Kubernetes, reading kubeconfig the way kubectl does (each file in `$KUBECONFIG`, else `~/.kube/config`) and checking that the context reaches the cluster; Temporal address and namespace; cloud credentials; the Docker daemon for local; the API's login. | `seki check <env>` says what fails and how to fix it, from the CLI as well as the UI. | idea: profiles and setup |
| **Secrets store.** Seki's built-in store (see Secrets): a key on this Mac only, secrets encrypted in the database, the env files imported once. | No plaintext secret file is needed, and nothing syncs off the Mac. | idea: local storage |

### Phase 7: Post-deploy checks

| Work | Done when | From |
|---|---|---|
| **Check Temporal after a deploy.** A `temporal` read step, through the environment's Temporal connection. It fails on workflows that failed or timed out since the deploy started (a capture from the deploy step). | A failed workflow after the deploy fails the check and names it. | backlog |
| **Check API and worker pods after a deploy.** A `kube` read step, through the Kubernetes API with the environment's context. It reads pod status, restarts and recent error log lines since the deploy. | A restarted pod, or error lines since the deploy, fail the check and appear in its output. | backlog |

### Phase 8: Drafting

| Work | Done when | From |
|---|---|---|
| **Release and PR pickers.** Pick instead of typing: **+ release** lists recent releases of the service repo, and a PR picker lists my open PRs to draft a PR plan from. | Both lists come from `gh` and start a draft in one click. | backlog |
| **Draft PR plans from each PR's diff and labels.** Instead of stubs, deterministically: migrations become migration and `sql` steps, and changed routes become `http` steps. Claude fills in the rest and puts it. | A PR touching a route and a migration drafts both steps. | idea: draft from diff |

### Phase 9: Packaging

| Work | Done when | From |
|---|---|---|
| **Single binary.** `cargo install` and Homebrew, with the UI built into the binary, for macOS arm64 and x86_64. | `brew install` works and seki runs from any folder. | idea: packaging |
| **Docker, only for a shared seki.** A container can't easily see the host's kubeconfig, `gh` login, keychain or Docker daemon, so this suits a hosted seki, not local use. The owner decides (open question 6). | Decided. | idea: packaging |

*Already done, so not in the plan: the release report can post itself through a Slack webhook (`report: {slack: SLACK_WEBHOOK_URL}`).*

**Rollback:** `seki export` writes the YAML tree the old seki reads, so going back is one command and the previous binary.

## Alternatives considered

| Option | Why not |
|---|---|
| RocksDB | Built for heavy write load and large data. It pulls a C++ build into every install, and compaction and options to tune. Nothing in seki uses what it's good at. |
| fjall | Pure-Rust LSM, a fair second choice. An LSM's strengths are write throughput and size, which seki doesn't need, and it is younger than redb. |
| sled | Long-running beta with an unstable on-disk format. |
| Plans in a git repo of their own | Versioning for free, but no transactions, a folder still to keep in sync, and runs still need a store. `seki export` can feed one if wanted. |
| Keep per-write gates, improve the UI | Still asks mid-run, still one write at a time, and still trains people to click Approve without reading. |

## Risks

- **Review fatigue moves to the brief.** Mitigation: diff against the last approved version, reads folded, rehearsal evidence.
- **Plans are harder to edit by hand.** Mitigation: `plan get` / `put` round-trip the YAML. The UI can edit source and puts it on save.
- **A stricter compiler rejects existing flows.** Mitigation: import reports problems as warnings, and protected runs enforce them only after phase 5.
- **One file holds everything.** Mitigation: a copy before each migration, plus `seki export` on a schedule the user chooses.

## Open questions

1. Should approving a protected run also ask for Touch ID, by keeping the secrets key in the Secure Enclave with Touch ID required? That ties approval to a person being there, not to anything that can call the API.
1. Release report: edit the text at review time, with captures filled at the end (proposed), or keep a hold before posting?
1. Should prod require a passed rehearsal of the same version on staging?
1. Should local `run` steps use a git worktree per run instead of checking out tags in the user's checkout?
1. Default `review_ttl` for prod: 24 hours?
1. Docker: build an image for a shared seki, or stay a single binary only?

## Acceptance criteria

1. `seki import ~/Workspace/shop` brings in every flow and run. After that, seki runs a release with the repo's `seki/` folder removed.
1. `plan put` with a misspelled capture is refused with the step and field. Nothing is stored.
1. Editing `common/health` makes new versions of the plans that use it. A running or approved version is unchanged.
1. Killing seki during an http write and starting it again resends with the same idempotency key, and the server sees one write.
1. Killing seki during a workflow and starting it again reattaches to the same GitHub run. No second dispatch.
1. An approved prod run with no holds finishes with no prompts, including when a section fails.
1. Changing one step after approval shows only that step in the brief. Approve is needed again.
1. A second run on an environment with a run going is refused in preflight.
1. No secret value appears in `seki.redb` (grep of the file for each test secret finds nothing).
1. The binary builds with no C or C++ toolchain beyond what Rust needs.
1. A sample project, with its own login, release template and resource kinds, runs with no code change. The guard test finds no service words in `src/`, `ui/`, the README or the docs.

## Implementation contract

| Area | Change |
|---|---|
| New | `src/db.rs` (tables, open, migrate), `src/plans.rs` (put, versions, hashing), `src/journal.rs` (events, fold, write-ahead), `src/review.rs` (brief, binding, diff), `src/preflight.rs`, `src/import.rs`, `src/cli.rs` |
| Modify | `flow.rs` reads sources from the DB and adds the step contract checks; `run.rs` runs from the journal; `gate.rs` becomes holds; `project.rs` loads from the DB, with auth profiles, the release template and free-form resource kinds; `exec.rs` logs in through auth profiles; `release.rs` drafts from the template; `main.rs` routes for plans, reviews, briefs; `ui/app.js` brief view |
| Remove | `store.rs` (run files), `gates:` policies, reading `<repo>/seki/` |
| Dependencies | `redb`, `sha2`; for secrets in phase 6, `chacha20poly1305` and the macOS Security framework for the device-only key |

### Invariants

- No side effect without a committed `step_started`.
- A run executes exactly one compiled plan. That plan never changes.
- No run with writes on a protected environment starts without a valid review.
- An unsafe write with an unknown outcome is never repeated by seki on its own.
- Every write a run can make appears in the brief that approved it.
- Secret values never reach the database or the journal.
- Seki's code names no service: no routes, cookie or secret names, domain objects or release shapes outside a test's sample project.

*The contract above covers phases 1–4. A language model inside seki is a non-goal in every phase.*
