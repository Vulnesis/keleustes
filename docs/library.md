# The library as files

Agents, crews, skills and every other library item are kept as files in a
folder that is its own git repository. You can edit them in any editor, and
Keleustes reads the edits back in. The database is an index of the folder:
the app still lists, versions and installs items from it.

The folder is `library` in the data directory (on Linux
`~/.local/share/keleustes/library`). Settings, Persistence:

| Setting | Default | Meaning |
|---|---|---|
| `library.files` | `true` | `false` leaves the folder alone and keeps the library in the database only. |
| `library.dir` | empty | Another folder for the library. |

`keleustes library install` adds an agent or skill to a coding harness
([Offers](recommendations.md#offers)). `keleustes library dir` prints the folder. `keleustes library sync` runs one
pass now. The running app also runs one at start, after every save in the
app, and every 3 seconds.

## The Files tab

Library, Files shows the folder as a tree, with each file's state:

| State | Meaning |
|---|---|
| In step | The library holds what the file says. |
| Edited | Changed on disk and not read in yet; the next pass reads it. |
| Refused | The checks refused this text. The reason is shown; the file is left as written. |
| Read-only | A builtin copy under `builtin/`. |

- Save checks the text, then writes the file and puts it in use. A text
  the checks refuse changes nothing: the reason is shown and your edit
  stays in the editor. A save can rewrite the file in its usual form (an
  agent's front matter in a fixed order); the editor shows the result.
- Save is refused when the file changed since you opened it. Open it
  again first.
- Restore previous goes back one version (see
  [The last working version](#the-last-working-version)).
- New file takes a path from the layout below (`agents/ana.md`,
  `workflows/nightly.yaml`) and opens the shape of that kind.
- Delete removes the file and the item it holds, the same as deleting
  it in a file manager.
- On a builtin, Make my own opens a copy at the same path without
  `builtin/`; save it to use it in place of the builtin.
- A file that changes on disk while open is reloaded, unless it has
  unsaved edits.

The tab writes only library files and `models.yaml`; a path with `..`, a
hidden part or outside the layout is refused.

With `library.files` off, the tab shows and changes the items in the
database, without files. Change the model tiers in Settings then.

## The last working version

A change takes effect only when it passes its checks. Until then the last
version that passed stays in use, also after a restart. Changes take
effect without a restart.

Keleustes keeps two texts of every file in the database: the version in
use and the one before it. Restore previous in the Files tab uses them:

- When the file holds an edit that was refused, it puts back the version
  in use.
- Otherwise it puts back the version before, which is checked again
  first. Pressing it again undoes the restore.

Older versions are in the folder's git history.

Recommendation rules, readiness changes and model advice are used from the
accepted text, never straight from the folder. Rule files that were in use before Keleustes kept accepted
texts are taken in once, at the first start.

## The Map tab

Library, Map draws what starts each published workflow and what it uses,
in columns:

Triggers → Workflows → Crews → Agents → Skills, and Workflows → Model tiers.

- A trigger box is shared by every workflow it starts (`label sf:fix`,
  a cron schedule).
- A crew step joins its workflow to the crew, or to the agent when it
  names one agent. A saved crew or agent is drawn in place of the builtin
  with that name, as runs use it; a builtin shows "builtin".
- An agent joins the skills its file lists. A skill that is not in the
  library is drawn in red: the agent runs without it.
- A step that names a tier joins its workflow to the tier, and a decision
  step joins `decide`. Each tier shows the model `models.yaml` gives it.
- A name no saved or builtin item has is drawn in red ("not found").

Picking a box lights everything upstream and downstream of it. A box
with a file opens it in the Files tab; a workflow also opens in
Workflows. Only items a published workflow reaches are drawn.

## Layout

| Item | File |
|---|---|
| Agent | `agents/<name>.md` |
| Crew | `crews/<name>.yaml` |
| Skill | `skills/<name>/SKILL.md` |
| Any other kind (`prompt`, `command`, `process`, `hook`, `mcp`, `repo`, `budget`, `provider`, `rewrite`) | `<kind>/<name>.md` |
| Model tiers | `models.yaml` (see [Model tiers](#model-tiers-modelsyaml)) |
| Workflow | `workflows/<slug>.yaml` |
| Recommendation rules (docs/recommendations.md) | `recommendations/<name>.yaml` |
| Checks that recommended git hooks run (docs/recommendations.md) | `git-hooks/<name>.sh` |
| Readiness rules: changes and your own (docs/readiness.md) | `readiness/<name>.yaml` |
| Advice for finding a local model (docs/local-llm.md) | `model-advice/<name>.yaml` |
| Launch profile (docs/local-llm.md) | `launch-profiles/<id>.yaml` |
| What Keleustes ships (read-only) | The same paths under `builtin/` |

A `:` in a name is written as `+` in the file name, so `belai:security` is
`agents/belai+security.md`. The name inside the file is the one that counts.

### Agents

Claude-style Markdown: front matter, then the system prompt.

```markdown
---
name: belai:fixer
description: Fixes failing tests
display_name: Fixer
tools: Read, Edit, Bash
model: anthropic/claude-sonnet-5-5
skills: triage, test-fixer
meta: {"mode":"worker","kanban":{"lists":["todo"]}}
---
You fix failing tests with the smallest change.
```

- `model` is `provider/model`, or a model alone.
- `skills` is the profile's skill list, on its own line.
- `meta` holds the rest of the belai profile (kanban, workspace, budget and
  the other routing settings) as one line of JSON.
- The avatar and the agent's attached files stay in the app.

A plain Claude agent file with only `name`, `description`, `tools` and a
prompt is a valid agent.

### Crews

```yaml
name: fixers
description: Two fixers and a reviewer
process: parallel
members:
- agent: belai:fixer
  role: fix
  count: 2
- agent: belai:reviewer
  role: review
  count: 1
```

### Skills and other items

A skill is its `SKILL.md` exactly as written; the folder name is the skill's
name. Other items have a small front matter (`kind`, `name`,
`description`) and then the body as the app stores it (JSON for `hook`,
`mcp`, `repo`, `budget`, `provider` and `rewrite`).

## Workflows

`workflows/<slug>.yaml` holds a workflow's published version:

```yaml
name: Fix an issue
description: A crew fixes a labelled issue.
enabled: true
graph:
  nodes:
  - id: n1
    type: trigger
    title: Label sf:fix
    config:
      kind: label
      label: sf:fix
  edges: []
```

- Saving the file publishes a new version (note "edited on disk"),
  through the same checks as Publish in the editor. Every schedule must
  also come up, and a crew or agent the edit adds must exist.
- Graph, name, description, enabled state and triggers change together. A
  file the checks refuse is left on disk and changes none of them.
- A draft in the app is left as it is. Publishing it later replaces the
  file's version.
- `enabled: false` turns the workflow off.
- A new file creates and publishes a workflow; deleting the file
  archives it (refused while it has active runs, and the file comes
  back).
- Drafts stay in the app until they are published.
- A default the factory seeded (Settings, Defaults) gets a file once a
  person has changed it; the others follow the catalogue.

Runs keep the version they started on.

## What Keleustes ships

`builtin/` holds read-only copies of what Keleustes ships, written again on
every pass (an edit there is undone).

- **Agents and crews**: copy one into `agents/` or `crews/` to change it. A
  saved agent with a builtin's name is used in its place; a saved crew with
  a builtin's name sets that crew's members.
- **Recommendation rules**: copy a rule into a file in `recommendations/`.
  A rule with a built-in's id replaces it.
- **Checks**: copy one into `git-hooks/`. A check with a built-in's name
  replaces it.
- **Readiness rules and model advice**: write only the values you change in
  `readiness/` or `model-advice/`. The rest follows the builtin files.

In the repository, the shipped files other than the agents and crews are in
`library/`, in this same layout. They are compiled in, so the app works
without any file, and a test runs each one through its checks.

## Proposing a file to Keleustes

**Propose to Keleustes** in the Files tab, or asking Tune, offers up to ten of
your files to everyone, at the same paths under `library/` in
`Vulnesis/keleustes`. It uses the GitHub account Keleustes is signed in with:

- **With push access**, it opens a pull request.
- **Without it**, the branch goes to your fork, which is created if you have
  none, and an issue that links to the change is opened. No pull request is
  opened for you. A maintainer takes it from the issue.

What to know:

- All of it is **public**. You see the repository, the account, the branch, the
  title, the description and every file whole before anything is sent.
- The commit shows the account's email address, unless **Keep my email
  addresses private** is on in its GitHub settings.
- Only a version that is in use can be proposed. If a file changes after you
  reviewed it, review it again.
- These stop a file: something that looks like a secret, characters that do
  not show, a path in a home folder, the full name of a private repository
  Keleustes knows, a hook that carries scripts, and an MCP server with a
  written-out value in its environment or headers.
- These are pointed out: the name of one of your hosts, the short name of a
  private repository, an email address. Other private details are yours to
  spot.
- Settings, budgets, keys, `models.yaml`, checks in `git-hooks/` and launch
  profiles with a custom runtime cannot be proposed.

Once merged and released, recommendation rules, readiness changes, model advice
and launch profiles become defaults. Other kinds become read-only copies under
`builtin/` that people can choose to use.

## Model tiers: models.yaml

`models.yaml` at the top of the folder names the model for each tier. A
workflow step picks a tier with `tier` (in the step's settings, "Model
tier"); the tier picks the model.

```yaml
tiers:
  smart:
    model: anthropic/claude-opus-5-5
    use: Code changes and planning.
  fast:
    model: anthropic/claude-haiku-5-5
    use: Filtering tool output, summaries, and runs a budget downgrades.
  decide:
    model: anthropic/claude-sonnet-5-5
    fallback: openai/gpt-x
    use: Closed questions answered with a confidence (decision steps).
agents:
  belai:security: anthropic/claude-opus-5-5
```

| Tier | Used for | Setting it fills |
|---|---|---|
| `smart` | Steps that name it, and the default when no routing rule, agent or step names a model | `models.default` |
| `fast` | Steps that name it, and every run a budget downgrades | `models.fast` |
| `decide` | Decision steps | `systemone.model` (and `systemone.fallback`) |

`agents` is the model per agent (`models.agents`), which beats the
agent's own model.

- A model is `provider/model`; empty leaves the choice to each host.
- `use` is a note for people; it is kept as you write it.
- An edit is saved as a settings change, checked and audited like one
  made in Settings. A tier that does not exist, an unknown key, or a model
  that is not `provider/model` is refused and left on disk.
- A change in Settings rewrites the file.
- Deleting the file writes it again from the settings.

A step that names a tier runs on the tier's model even when the routing
queue would pick another, the same as a step that names a model. A model
named on the step beats its tier.

## How the two stay in step

Each pass reads the folder first, then writes what the database holds.

- **Edited on disk**: the file is saved through the same checks as a save
  in the app, as a new version with the note "edited on disk".
- **Refused**: a file the checks refuse is left on disk as you wrote it,
  and the last working version stays in use. The refusal is in the audit ledger, and the file is not tried again until
  it changes.
- **New file**: a new item.
- **Name changed in the file**: the item is renamed and its file moves.
- **File deleted**: the item is deleted.
- **Saved or deleted in the app**: the file is written or removed.
- **First pass**: with an empty folder, the whole library is written out.
  Files already in the folder are read in, and nothing is deleted.
  Changing `library.dir` starts with a first pass on the new folder.

Machines that share a database each keep their own folder, and Keleustes
tracks each one separately: a file that was never in your folder is written
there, not taken as deleted. Deleting a file that was in step deletes the
item for every machine. `library.id` in the data directory names this
install; do not copy it to another machine.

Renaming a file without changing the name inside it deletes the item and
creates a new one, so its version history starts again. Change the name in
the file instead.

Every pass that changed something is one git commit in the folder, by
`Keleustes <keleustes@localhost>`, with a message listing the files. Edits
read from disk are also in the audit ledger (kind `library`). Without git
on the machine, the files are kept the same way with no commits.

A file over 1 MiB, a hidden file and anything outside the layout above is
ignored.
