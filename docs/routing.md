# Routing

Every unit of agent work waits in one queue until a harness, a model and a
host can take it. Work comes from many places: workflow steps, `keleustes
route submit`, a host asking for work on another (A2A), jobs. Harnesses
have limits too: subscription windows, API credit, budgets, free slots and
the machine itself.

For each item the router:

1. names its **kind**;
2. lists the **candidates** (host × harness × model);
3. refuses the ones a **gate** stops;
4. **scores** the rest and reserves the best.

When nothing passes, the item **parks**: you get a notice and a task, the
source event is kept, and you can retry, route it where you choose, or give
up.

## Where work comes from

| Source | How it enters | What happens once routed |
|---|---|---|
| Workflow worker and crew steps | The engine asks the router where to run each step. | The step dispatches to the chosen host. If the step names no model, it uses the router's. |
| `keleustes route submit` | The CLI submits the prompt, labels, repo and so on. | The router dispatches it: a session, worker, crew, or a harness session. |
| New session dialog, Node **Auto (best host)** | The console submits the prompt, directory, clone repo, agent, crew, mode and model (source `console`). | The dialog follows the dispatch into the new session. If nothing can take it, the dialog says why, the work waits in Routing, and it starts when a host frees up. With no host online, **Queue it for the first free host** picks Auto. |
| A host asking for work on "any" node | The fleet `Request` RPC from belai. | The eligible host with the best score takes it. Policy and approval are unchanged. |
| Jobs | The job hub's host picker. | The host with the fewest open jobs is preferred, then the router's score orders them. |

A step pinned with `runOn: node:<id>` becomes a pinned item. With
`runOnFallback: any` the pin is dropped and any host may take it; with
`fail` the step fails when the pinned host refuses.

## Kinds

The kinds are:

| Kind | Meaning |
|---|---|
| `code_smart` | Careful code work. |
| `code_fast` | Small, quick changes. |
| `review` | Reading and judging code or a change. |
| `plan` | Design, breaking work down, deciding. |
| `chat` | A question; no code change. |
| `vision` | Needs images. |
| `long_context` | Very long input. |
| `local_only` | Never leaves your machines. |

The first of these that applies names the kind:

1. A kind given with the work (`--kind`, a step's `taskKind`).
2. Your rules, in order: **Settings → Routing → Kind rules**, a JSON list
   of `{label, agent, stepType, jobKind, kind}`. A rule matches when every
   field it sets matches.
3. Images, which make it `vision`.
4. Input over 60,000 characters, which makes it `long_context`.
5. Labels:
   - `quick`, `typo`, `docs`, `chore` → `code_fast`
   - `security`, `refactor`, `bug` → `code_smart`
   - `review` → `review`
   - `plan`, `design` → `plan`
   - `question` → `chat`
   - `local`, `private` → `local_only`
6. A gate step, a reviewer agent or a review job → `review`. A planner or
   architect agent → `plan`. A crew → `code_smart`.
7. The classifier, when nothing above applied and it is on (the default).
   It asks the first enabled local model provider. The model sees a fixed
   instruction and the first 4 KiB of the input, with secrets scrubbed.
   Answers below 60% confidence are ignored. Answers are cached by input,
   so the same input is never classified twice.
8. **Settings → Routing → Kind when nothing names one** (`code_smart`).

The item records where its kind came from: `pinned`, `rule`, `classifier`
or `default`.

## Models

Models for a kind are tried in this order:

1. A model given with the work (or the pin).
2. **Models per kind**, a JSON object such as
   `{"code_fast": ["anthropic/claude-haiku", "openai/gpt-mini"]}`, best
   first.
3. Your model routing rules, which are now told the kind and
   labels.
4. Each factory provider's default model. Its fast model is used for every
   kind except `code_smart`, `review`, `plan`, `long_context` and `vision`.

When nothing names a model, the router chooses only the host, and the step's
own model choice applies.

## Gates

A candidate is refused by the first gate it fails, and the refusal says
why in plain words (for example "anthropic 5h window on build-01 is 100%
used (resets in 1h00)").

- **Hard** gates refuse even a pinned item.
- **Soft** gates can be passed when you route an item by hand with **Pass
  soft refusals** (`--force`).

| Gate | Refuses when | Kind |
|---|---|---|
| `belai` | The host runs harnesses without belai, and the work needs belai or there is a belai to do it. | hard |
| `offline` | The host is offline or revoked. | hard |
| `halted` | The factory is paused or stopped, or a maintenance window holds dispatch. | hard |
| `harness` | The host does not take this kind of work (session, worker, crew, job), or is a model broker. A harness session also needs the harness installed, signed in (or a key it can be granted) and offering the mode. A host that lists its models must offer the model. | hard |
| `agent` | The host advertises agents or crews and not the one asked for. | hard |
| `repo` | The host neither holds the repository nor can clone it. A host that lists no folders is assumed to be able to. | hard |
| `needs` | The step's readiness needs are not ready on that machine. | hard |
| `slots` | Every slot is taken: open dispatched sessions plus reservations, against the host's session limit (4 when it sets none). | soft |
| `quota` | A plan window is full (100%). On the first pass it also refuses a window at or past **routing.plan_limit_skip** (90%). That pass is repeated without the threshold when no host passes, so nearly used is fine when it is all there is. | soft |
| `credit` | The provider has no credit left, or was refused for lack of credit (hard). Or what is left is less than the item's estimate (soft). | hard / soft |
| `budget` | A budget whose action is **hard stop** is reached. Budgets that pause the run or ask a person still work as before, on the step. | hard |
| `hardware` | The machine is overloaded: 1-minute load over 1.5 per CPU, less than 1 GiB RAM free, or less than 2 GiB disk free. Unknown hardware never refuses. | soft |

Plan windows are `5h`, `1d` (daily), `7d`, `30d` (monthly), `rpm` and
`tpm`. belai reports them exactly or as estimates.

## Without belai

A host that has no belai ([harness-sessions.md](harness-sessions.md)) can
still take a plain session, when:

- no host with belai is online that takes sessions (one that is full counts as
  online), or the work is pinned to the host without;
- a harness there is signed in, and its provider is that of the model the work
  names, if it names one. With none named the harness uses its own;
- the folder is known: the work's directory, the host's folder with the
  repository's name, or the only folder it has;
- nothing in the work is belai's alone: a worker, crew or job, `goal` mode, a
  branch, a model tier, a token budget, a vault key, or a start option such as
  `effort` or `dirs`.

Everything else waits for belai, and the reason says what needs it ("its branch
needs belai").

## Score

Each candidate that passes gets a score. Each term is between 0 and 1,
times its weight:

| Term | Weight | Higher when |
|---|---|---|
| `tier` | 3 | The model is earlier in the kind's list. |
| `quota` | 2 | More of the plan window is left. |
| `credit` | 1 | More credit is left (full at four times the low line). |
| `slots` | 2 | More slots are free. |
| `hardware` | 1 | Lower load per CPU (unknown counts as half). |
| `repo` | 1.5 | The host holds the repository (half when it can clone it). |
| `startup` | 0.5 | The harness starts faster. |
| `cost` | 1 | A signed-in subscription with a plan window rather than metered credit. |

Change the weights with **Settings → Routing → Score weights** (JSON). The
score is deterministic and ties go to the lower node id. Each decision
keeps the top three candidates with their terms, and every refusal.

Capacity is reserved for ten minutes when an item is routed, so two items
cannot take the last slot before the host reports again. The reservation
is released once the host starts the work or refuses it.

## When nothing can take it

The item parks. It keeps:

- the source event, as it arrived, with secrets scrubbed and capped at 64 KiB;
- the request;
- the decision.

It is tried again on its own:

- at the earliest known recovery, such as when the first full window
  resets;
- whenever something changes: a host comes online or reports, a session
  ends, credit changes, the factory resumes.

Its priority rises by one step for every 15 minutes it waits, so low
priority work is never starved.

You hear about it:

- a desktop notice (bursts are combined; **Settings → Notifications → Work
  nothing can take**, quiet hours and mute apply);
- the chat webhook (`route.parked` counts as an escalation);
- a **Nothing to route to** checkpoint in **Needs you**, for workflow
  steps.

What you can do, in the app (**Routing**), on the checkpoint, or on the
command line:

| Action | Command | Effect |
|---|---|---|
| Retry now | `keleustes route retry ID` | Routes it again at once. |
| Route to… | `keleustes route pin ID --node N [--harness H] [--provider P --model M] [--force]` | Runs it exactly there. Soft refusals pass only with `--force`. A hard refusal keeps it parked, still pinned, until the gate clears. |
| Change kind | `keleustes route kind ID KIND` | A different kind, so different models; routes again. |
| Give up | `keleustes route cancel ID` | Cancels it. A workflow step waiting on it fails with `unrouted_cancelled`. |
| Requeue | `keleustes route requeue ID` | A finished item (failed, cancelled, done) again, as a new item with the same event and request. A workflow step is retried with its run instead. |

An item that stays parked longer than **Hours parked work waits before it
fails** fails. Unset, that is the autonomy no-host timeout. Its step fails
with `no_host_timeout`. When no host holds the repository and none can clone
it, the step fails at once with `no_host_for_repo`.

Every action is audited (`routing.item`) with who did it.

## Credit

- **OpenRouter** is read from the provider (`GET /api/v1/credits`) every 15
  minutes with the vault key.
- **Other providers**: set a balance, or add a top-up, in **Routing →
  Capacity** or with `keleustes credit set PROVIDER DOLLARS [--top-up]
  [--low-at DOLLARS]`. Spend Keleustes tracks after that is subtracted.

When a provider refuses for lack of credit (HTTP 402, "credit balance is too
low", "exceeded your current quota" and similar):

- the provider is marked out of credit;
- the item goes back in the queue for another provider;
- `credit.exhausted` is emitted.

A new balance, a top-up or a fresh OpenRouter read clears the mark.
`credit.low` is emitted once each time what is left falls to the low line
(5 dollars by default). Every balance change is audited
(`routing.credit`).

`keleustes credit show [--refresh]` lists what is left.

## Host signals over time

Hosts report at very different rates: belai on every heartbeat, brokers on
their own clock, sessions when their plan changes. Stored as they arrive,
storage would grow with the chattiest host, and hosts would weigh unequally.
So Keleustes samples every host on its own clock instead:

- **Once per epoch-aligned minute.** Every host and every signal is sampled
  at the same instant, so each (host, signal) pair gets exactly one row per
  minute whatever it sent. Values pushed between samples fold into the same
  row: min, max, sum, count and last.
- **A fixed list of signals**, so the number of series is bounded:
  - slots used and slots max;
  - 1-minute load, CPU count, RAM free and total, disk free;
  - GPU utilisation and VRAM free per GPU (at most 8);
  - plan window use per provider and window;
  - credit per provider;
  - for brokers: requests in flight, queued, tokens per second, the slowest
    median time to first token, and errors.

  Anything else is dropped and counted.
- **Gaps stay gaps.** A minute with no report has no row. A signal more than
  two minutes old reads as unknown, never as the last value, and unknown
  hardware never passes or fails a gate. Load is averaged over the last few
  minutes, so one spike does not ban a host.
- **Roll-ups and retention.** Minutes roll up to 15-minute and hourly rows.
  Each tier is kept for:
  - minutes: 48 hours;
  - 15 minutes: 30 days;
  - hours: 400 days.

  Change these in **Settings → Routing**. The minute tier is kept for at
  least 3 hours. Compaction runs hourly. It recomputes from the finer tier,
  so running it twice, or from two processes on a shared database, changes
  nothing. Storage stays near hosts × signals × 15,360 rows at the defaults.

belai reports the machine (cores, load, memory, disk, GPUs) in its host
status; older belai versions report none, which reads as unknown. Brokers
report theirs in broker status. The old `broker_metrics` table is no longer
written; its rows age out.

## Watching it

- **Routing** screen:
  - **Queue**: each item's state, kind, wait and decision, with its
    candidates, refusals and source event.
  - **Capacity**: slots, windows, hardware and credit.
  - **Rules**: the kinds, tiers and weights in force.
- The cockpit's **Waiting for a host** tile.
- `keleustes route list [--state parked|all]`, `show ID`, `explain ID`,
  `capacity`.

Events: `route.queued`, `route.routed`, `route.dispatched`, `route.parked`,
`route.unparked`, `route.failed`, `route.cancelled`, `credit.changed`,
`credit.low`, `credit.exhausted`.

## Settings

| Key | Default | Meaning |
|---|---|---|
| `router.default_kind` | `code_smart` | The kind when nothing names one. |
| `router.classifier` | `true` | Ask a local model for the kind. |
| `router.kind_rules` | empty | JSON list of kind rules. |
| `router.tiers` | empty | JSON object: kind → models, best first. |
| `router.weights` | see Score | JSON object of score weights. |
| `router.park_ttl_hours` | the autonomy no-host timeout | Hours parked work waits before it fails. |
| `router.retention_1m_hours` | `48` | Hours of minute samples (3 to 336). |
| `router.retention_15m_days` | `30` | Days of 15-minute samples. |
| `router.retention_1h_days` | `400` | Days of hourly samples. |
| `notify.routing` | `true` | Notices for parked work and credit. |
| `routing.plan_limit_skip` | `0.9` | Plan window use that refuses on the first pass. |
