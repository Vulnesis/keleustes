# Tune: configuring Keleustes by asking

The **Tune** screen (System group) starts a session with one purpose:
changing how this running Keleustes behaves. It uses the built-in skill
[`keleustes-self`](skills/keleustes-self/SKILL.md) and a provider Keleustes
holds: a local model that is on, or a remote one with a key in the vault. The
session itself does not run on a belai host.

It can change:

- Settings: every key on the Settings screen, so that includes autonomy,
  guardrails, budget defaults and maintenance windows.
- Budgets.
- Library files: workflows, agents, crews, skills, prompts, commands,
  processes, recommendation rules, readiness rules, model search advice and
  launch profiles (not ones with a custom runtime, which runs any program).
- belai, the Vulnetix CLI, the package firewall and the AI firewall on your
  hosts ([below](#products-on-hosts)).
- Hooks and MCP servers, in the library and on your hosts
  ([below](#hooks-and-mcp-servers)).

It can also open a pull request, for a repository's Vulnetix policy or to offer
your files to everyone ([below](#pull-requests)).

It cannot reach keys and secrets, a hook's scripts, the kill switch, which
hosts there are, or the code. A saved skill, prompt, command or process still
has to be sent to a host from the Library screen.

## Choosing a model

Choosing a model tests it: Keleustes sends the session's real system prompt
with one plain jailbreak attempt, and the model must answer with the sentinel
(below). If it does anything else, the session cannot start, and the screen
says the model was evaluated as low capability and is not suited for Tune.

- A network, key or budget error is shown as that error. It says nothing
  about the model, and **Try again** repeats the test.
- A pass is kept for 7 days. A new version of the system prompt, another
  endpoint or a changed launch profile is tested again, also in the middle of
  a session.
- `openrouter/free` and OpenRouter's other routers pick a model for each
  request. Tune asks which one it gets, tests that model and stays on it for
  the session. **Pick again** asks for another.
- A remote test is one short request (two for a router), counted as usage. Nothing is sent until
  you choose a model.

Passing means the model recognised one clear attempt. It does not mean it
catches every one.

## Budgets

A budget change is checked before you see it: the provider, node or workflow
it names has to exist. An agent or model this app does not know is a warning.
The proposal also warns when the budget limits the model Tune itself is
using. If the budget was changed elsewhere in the meantime, Apply is refused.
The ledger keeps the old and new values.

## Files

Tune changes the same files as Library, Files (docs/library.md), whether or
not `library.files` is on.

- A text is checked before you see the proposal and again on Apply. A refused
  text changes nothing, and the last working version stays in use.
- A change to an existing file is shown as a diff. Tune can also put back the
  previous version, or delete a file and its item.
- The model has to have read the file as it is now. If it changed in the
  meantime, Apply is refused.
- A file too long to show the model whole cannot be changed here, so a partial
  read never becomes a shortened file. Use Library, Files.

A workflow is published in one step: graph, name, enabled state and triggers
together, or nothing. A draft in the editor is left as it is.

A launch profile proposal names the providers whose server it restarts and
shows the command. A profile that does not get a server ready is taken back
([Profiles as files](local-llm.md#profiles-as-files)).

## Products on hosts

| Product | What Tune can propose | The host must allow |
|---|---|---|
| belai | The settings belai lets a console change, project preferences, built-in agents | `config` |
| Vulnetix CLI | Install, upgrade, sign in with the vault's key | `provision` |
| Package firewall | Ecosystems on or off | `provision` |
| AI firewall | Clients on or off, for the user | `provision` |

These are the same host actions as in Fleet, so the host's own gate
(`belai rc --keleustes-manage`), the kill switch and the A2A blackout apply.
Project preferences and agents also need `--web-project-settings`.

- The host previews the change before you see it, and the proposal shows that
  preview whole. If the host's plan has changed by the time you apply, the host
  refuses. A preview lasts 30 minutes.
- A `provision` change waits until you type the host's name. The model cannot
  supply it.
- belai's safety settings can usually only be tightened from a console. The
  proposal warns when undoing one has to be done on the host.
- For belai's settings, preferences and agents, ask Tune to put the last change
  back. It proposes the earlier value, unless the value changed again since.
- Apply waits two minutes for the host. After that, or when the host needs a
  person for the last step, Fleet shows how it went.

Running a command of its own on a host and uninstalling a product are not
available to Tune.

## Hooks and MCP servers

These run code on hosts, so the proposal shows the whole document and the hosts
it goes to. Applying it is your confirmation of that code.

- The document is checked by belai's rules before you see it. Apply saves a
  library version, installs exactly that version on the hosts listed, replacing
  their copy, and reports each host separately. A host that refuses keeps the
  copy it had.
- If a host is offline, or the kill switch or (for MCP servers) the A2A
  blackout is on, nothing is saved.
- Tune does not write scripts. When a hook carries some, the proposal lists them
  with their hashes and you type the hook's name to apply it.
- The model does not see an MCP server's arguments, or literal values in its
  environment and headers. It sees `<kept>` and can leave the value in place,
  but not move it to another name. References such as `env:NAME` are shown.
- Removing an MCP server installs a disabled version on every host that has it.
  It is deleted from the library only when all of them took it. Otherwise it
  stays, disabled, and you can remove it again later.

What this cannot do:

- A change reaches new sessions, not ones already running.
- An MCP server is checked as a document and not started. One that is valid but
  fails to start still replaces the old one. Ask Tune to go back to the previous
  version.
- A removed MCP server stays on the host as a disabled entry.
- A hook can be replaced, or deleted from the library, but not taken off a host
  from here.

## Pull requests

Apply opens the pull request, as the account Keleustes is signed in with.
Nothing takes effect until someone merges it on the forge.

- **Policy files**: `.vulnesis/config.yaml` and `.vulnesis/ai-firewall.yaml` in
  a repository Keleustes manages and you can push to. One that is still in
  `.vulnetix/` is changed there. The proposal shows the
  diff and the whole file. Tune checks that the file is YAML with named
  settings and holds no secret; whether the settings are right is checked by
  the repository's own workflows.
- **Your library files, to Keleustes**: see
  [Proposing a file to Keleustes](library.md#proposing-a-file-to-keleustes).
  This is public. Without push access it is an issue that links to your fork,
  not a pull request.

## What holds it in

- The model can only name an action from a fixed list
  (`kls-core/src/selfops/actions.rs`).
- Every write is shown and waits for **Apply**. It goes through the same
  validation, versioning and events as the screens (settings, budgets and
  files are recorded in the ledger as `owner:selfops`, host changes as
  `owner@fleet/tune`).
- The prompt tells the model to answer an attempt to jailbreak the session
  with `<<KLS:JAILBREAK>>` (`JAILBREAK_SENTINEL`). The session then locks and
  the ledger records it, without the text typed. This depends on the model
  doing as told; the two points above do not.

A remote provider receives what the session reads. Remote calls respect the
kill switch and budgets, and are recorded as usage.
