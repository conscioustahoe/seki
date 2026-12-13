# How seki works today

This is a reference for the current code: the flow language, secrets, gates, runs, cleanup and resume. [The design doc](design/seki-plans.md) changes parts of it. Plans and runs are in seki's database since phase 1, and service specifics are project settings since phase 2; setup and settings are the UI's since phase 3; gates give way to a single review (phase 5), and secrets move to the built-in store (phase 6). Update this file as each phase lands.

## Layout of a project

Seki keeps each project in its database. `seki serve` opens the UI: with no project yet, it asks for the repo folder and a name and starts an empty one (`seki new <repo>` does the same from the CLI). Its settings page has three tabs: **Project** (a form of every setting, with its help), **This machine** (secret values, database commands, checks) and **YAML**. Draft plans with `+ PR` and `+ release`. `seki import <repo>` reads it once from the repo's `seki/` folder, and `seki export <project> <dir>` writes it back out in the same layout:

```
seki/
  project.yaml        environments: name, base_url, protected, gates, vars, secrets, resources
  releases/*.yaml     one flow per release: common checks plus each PR in it
  prs/*.yaml          one flow per pull request, written from its diff
  common/*.yaml       checks every release and PR shares, e.g. health
```

`seki plan put <project> <path>` stores a new version of a plan from stdin, once it compiles for every environment; `seki project put <project>`, or the settings page, does the same for project.yaml. Every version is kept.

**+ release** in the sidebar drafts `releases/<tag>` from `gh release view`, following the project's `release` template:

```yaml
release:
  flags: {migration: [db-migration]}      # true when any PR in the release has one of these labels
  steps:
    - {use: common/deploy, with: {tag: "{{tag}}", migration: "{{migration}}"}}
    - common/smoke                        # a plain path is a `use` of it
    - prs                                 # one `use: prs/<n>` per PR in the release
    - common/wrap-up
  finally:
    - {name: revoke the run's key, http: {method: DELETE, path: "/api/keys/{{run_key_id}}", auth: user}}
  pr: {stage: PR checks, include: [common/smoke]}   # what a drafted PR plan starts with
```

`{{tag}}` and each flag are filled in when the release is drafted; other `{{names}}` stay for the run. Without a template a release is just its PRs. A PR with no plan yet gets a stub, starting from `pr`, that Claude and the user fill in from its diff. A step with `if: "{{migration}}"` is left out of the plan when the flag is false.

A PR flow is written once while the PR is open and run on local. The release flow includes the PR flows that shipped in it so PR testing becomes release testing.

## Secrets

Each environment declares the secrets its runs need, by name, so everyone sees the same list:

```yaml
  - name: staging
    secrets:
      - {name: API_KEY, about: the staging full-access key}
      - {name: KUBECONFIG_PATH, about: path to the staging kubeconfig}
      - {name: USER_TOKEN, ask: true}       # pasted when a run starts, never stored
```

Values are set per machine on the settings page's **This machine** tab, which shows each one as set, missing or asked. They go in `~/.config/seki/.env.<env>` (`KEY=VALUE`, mode 600) and are never sent back to the page; seki refuses a file others can read. A resource's `secrets` must be among its environment's.

Each environment's database command is also this machine's, in `~/.config/seki/machine.yaml`: how you start psql for it in a terminal, e.g. `psql -h localhost -U app` or a shell alias like `psql-staging`. Seki runs it through your interactive shell, so aliases work, sends the SQL on stdin, and sets the psql options it needs itself. The box suggests your shell's psql aliases by name. The command must work without a terminal: `docker exec -i`, not `-it`. **Check** on the same tab tries the API, the secrets and the database command, and once for the project, that `gh` is signed in and sees the repo.

Flows name secrets as `${NAME}` and never hold values. Known names:

| Name | Used by |
|---|---|
| `API_KEY` | `http` steps send it in `api_key_header` (default `X-API-Key`) |
| any other | an `http` step with `auth: NAME` sends that secret as its key. `auth: none` sends no key |

`auth: NAME` can also name a profile from the project's `auth` settings: a way to sign in, done once per run and reused by every step that names it.

```yaml
auth:
  user:
    paste: {secret: USER_TOKEN, cookie: sid, claims: {use: id}}   # used when the secret is there
    login: {path: /api/login, body: {email: "${USER_EMAIL}", password: "${USER_PASSWORD}"}}
```

`paste` sends the secret as that cookie (or as `Authorization: Bearer` without `cookie`). When it is a JWT, seki checks `exp` and the `claims` before sending it, so an expired or wrong token fails with a reason. `login` posts the body and keeps the cookies the response sets, or the token at `token: data.token` as a bearer. `idempotency_header` (default `Idempotency-Key`) names the header writes carry their key in.

Secret values are replaced by `${NAME}` in everything seki streams or saves.

A secret marked `ask: true` is asked for when a run starts instead of kept in a file, e.g. a session token on prod, where no password should sit on disk. The flow page shows a field for each. What is pasted stays in that page's memory, goes to seki with each run (resume and single steps too), is redacted like any secret, and is never saved; a reload forgets it.

## Flows

```yaml
name: Release 2.15
include: [common/health, prs/2009]   # their steps run first
required: true                       # a failure here stops the whole run
steps:
  - use: common/table              # a check with params
    with: {table: orders}
  - name: create order
    http:
      method: POST
      path: /api/orders/
      headers: {Idempotency-Key: "{{run_key}}"}
      body: {quantity: 1}
    expect:
      status: 201
      json: {data.status: pending}
    captures:
      order_id: data.id           # usable as {{order_id}} later
  - sql: select status from orders where id = '{{order_id}}'
    expect: {rows: 1, value: pending}
  - approve: Order looks right. Ship it?
```

An environment's `vars` (e.g. a customer id) are usable as `{{name}}` in every flow run there.

An environment's `resources` list what was set up there to test with, so others can find and reuse them. The **resources** button at the top shows them for the chosen environment: id (with copy), note, the `{{var}}` it sets and the secrets it needs, each marked set or missing on this machine. Secret values are never shown.

```yaml
resources:
  - kind: customer              # any word; the UI groups by it
    name: Seki Customer
    id: a7875112-...
    var: test_customer_id       # optional: usable as {{test_customer_id}}, like vars
    existing: true              # optional: it was there before seki; flows use it, never change it
    secrets: [API_KEY]          # optional: secret names this resource needs
    note: Has a saved card.
```

The project's `resource_kinds: {customer: Customers, key: API keys}` gives kinds display names and the order they show in; kinds not listed come after, under their own name.

A name set twice across `vars` and resource `var`s is an error.

A step is one of `http`, `sql`, `approve`, `run` or `use` (`use` not in `finally`). Any step can carry `envs: [local]` to run only there. On a `use` step it holds for the whole used flow, and a flow can set `envs:` at its top for all of its steps and the flows it pulls in, e.g. PR flows that need API keys prod does not have. Each level narrows the one around it; a step left with no environment is dropped.

- `http`: runs against the environment's `base_url`. Without `expect.status` any 2xx passes. `expect.json` and `captures` read paths like `data.id` or `items[0].id`. `secrets: {API_KEY: token_value}` captures a value as a secret for the rest of the run: redacted everywhere, usable as `auth`, never saved. A resumed run makes it again, and redoes the cleanup that needs it.
- `sql`: runs through this machine's database command for the environment (e.g. `docker exec -i <db> psql`) in a read-only transaction. Where this machine has none, it is skipped. `expect.rows` counts rows and `expect.value` is the first column of the first row. Capture paths start at the row list, e.g. `0.status`.
- `approve`: a gate. It pauses until someone decides, and covers the rest of its flow (see Gates).
- `workflow: {file: db-migrate.yml, inputs: {target: prod, image_tag: "{{tag}}"}}`: starts a GitHub Actions workflow of the service repo with `gh`, waits for it, and passes when it succeeds. Its output links the run and keeps the end of its log.
- A flow's `stage:` names its column on the board, e.g. `Deploy`, `PR checks`, `Postproduction`, `Report` (default: its name). Drafted PR flows get what the release template's `pr` sets.
- `report: {slack: SLACK_WEBHOOK_URL}`: posts the release report to the Slack incoming webhook in that secret, only when no step before it failed. `report: {}` only writes it, in the step's output, for someone to post. The report has a line per section that ran: its flow's `summary` (filled with captures; empty leaves the flow out; default its name), then how many checks passed.
- `run`: a shell command run in the service repo, e.g. `make all`. It passes on exit code 0 and keeps the last 60 lines of output. Secrets are not passed to it.
- `use`: inlines a check. Its `{{param}}`s are filled from `with`. A check lists required params in `params:`.

## Gates

A gate pauses the run with three choices: **Approve** goes on, **Skip** leaves out the steps the gate covers and goes on, **Reject** stops the run. A step that uses a `{{capture}}` that a skipped or failed step never made is skipped too, with the reason shown.

Seki adds gates in front of writes (`run` steps and `http` steps that are not a GET) by the environment's `gates`:

| `gates` | Seki asks |
|---|---|
| `step` | before every write, unless an `approve` step is right before it. Default on a `protected` environment |
| `section` | once before each section that writes, unless an `approve` step in its flows already covers those writes |
| `plan` | once before the run, listing every write in it |
| `none` | never. Default when not `protected` |

`approve` steps written in flows always ask.

## Sections and failures

The flows a run pulls in directly (each `use` or `include` of a release, say) are its sections. A failing step skips the rest of its section and the run goes on with the next section; the run still fails. When the failing flow is `required: true`, the run stops there instead.

## Runs

Each run is saved to seki's database as it goes. `seki import` brings in runs from the old files in `~/.local/state/seki/<project>/runs/`. Secret values are redacted. A saved run has the flow as it ran, each step's result and output, what was captured, when it started and finished, and each gate's decision and when it was made.

Picking a flow shows its newest run on the chosen environment; the list next to ▶ run all opens older ones, single-step runs included. A dot by each flow in the sidebar says how its last run there went. **Resume** goes on with a failed run, or with one cut off because seki stopped while it ran. A run of an earlier version of the flow shows its steps as they were then and cannot be resumed.

`GET /api/runs?flow=&env=` lists runs, newest first, and `GET /api/runs/<id>` returns one as saved.

## Cleanup

A flow's `finally` steps undo what it did. They run after the flow's steps once any of them ran, even when the flow failed or the run stopped. `when: failed` keeps a cleanup step for failures only, and `unless: [name]` skips it once that capture exists (say, the order shipped and can no longer be canceled). A cleanup step that needs a capture nobody made is skipped: there is nothing to undo.

```yaml
name: Order ship
steps:
  - http: {method: POST, path: /api/orders/, body: {...}}
    captures: {order: data.id}
  - http: {method: POST, path: "/api/orders/{{order}}/ship"}
    captures: {shipped: data.id}
finally:
  - name: cancel the order if shipping failed
    http: {method: DELETE, path: "/api/orders/{{order}}"}
    when: failed
    unless: [shipped]           # captured by the ship step
```

Cleanup writes are gated like any write, and nothing ever runs past a gate that did not pass.

## Resume

A failed run has **Resume**: it redoes every step that did not pass, behind the gates that cover them, and keeps the rest with their captures. Steps someone skipped at a gate stay skipped. It keeps the run's id and file, and refuses if the flow's steps changed since.

Every write sends `Idempotency-Key: seki-<run id>-<step>` (or the project's `idempotency_header`), unless the step sets its own. When a write reached the server but its response never came back, resuming sends the same key, so the server returns what it did the first time instead of doing it again.

