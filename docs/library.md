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

`keleustes library dir` prints the folder. `keleustes library sync` runs one
pass now. The running app also runs one at start, after every save in the
app, and every 3 seconds.

## Layout

| Item | File |
|---|---|
| Agent | `agents/<name>.md` |
| Crew | `crews/<name>.yaml` |
| Skill | `skills/<name>/SKILL.md` |
| Any other kind (`prompt`, `command`, `process`, `hook`, `mcp`, `repo`, `budget`, `provider`, `rewrite`) | `<kind>/<name>.md` |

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

## How the two stay in step

Each pass reads the folder first, then writes what the database holds.

- **Edited on disk**: the file is saved through the same checks as a save
  in the app, as a new version with the note "edited on disk".
- **Refused**: a file the checks refuse is left on disk as you wrote it.
  The refusal is in the audit ledger, and the file is not tried again until
  it changes.
- **New file**: a new item.
- **Name changed in the file**: the item is renamed and its file moves.
- **File deleted**: the item is deleted.
- **Saved or deleted in the app**: the file is written or removed.
- **First pass**: with an empty folder, the whole library is written out.
  Files already in the folder are read in, and nothing is deleted.

Renaming a file without changing the name inside it deletes the item and
creates a new one, so its version history starts again. Change the name in
the file instead.

Every pass that changed something is one git commit in the folder, by
`Keleustes <keleustes@localhost>`, with a message listing the files. Edits
read from disk are also in the audit ledger (kind `library`). Without git
on the machine, the files are kept the same way with no commits.

A file over 1 MiB, a hidden file and anything outside the layout above is
ignored.
