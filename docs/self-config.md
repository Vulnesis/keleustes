# Tune: configuring Keleustes by asking

The **Tune** screen (System group) starts a session with one purpose:
changing how this running Keleustes behaves. It uses the built-in skill
[`keleustes-self`](skills/keleustes-self/SKILL.md) and a provider Keleustes
holds: a local model that is on, or a remote one with a key in the vault. No
belai host takes part.

It can change:

- Settings: every key on the Settings screen, so that includes autonomy,
  guardrails, budget defaults and maintenance windows.
- Budgets.
- Library files: workflows, agents, crews, skills, prompts, commands,
  processes, recommendation rules, readiness rules, model search advice and
  launch profiles (not ones with a custom runtime, which runs any program).

It cannot reach keys and secrets, hooks, MCP servers, the kill switch, nodes
or the code. A saved skill, prompt, command or process still has to be sent to a host from the
Library screen.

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
- A remote test is one short request, counted as usage. Nothing is sent until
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

## What holds it in

- The model can only name an action from a fixed list
  (`kls-core/src/selfops/actions.rs`).
- Every write is shown and waits for **Apply**. It goes through the same
  validation, versioning and events as the screens (settings, budgets and
  files are recorded in the ledger as `owner:selfops`).
- The prompt tells the model to answer an attempt to jailbreak the session
  with `<<KLS:JAILBREAK>>` (`JAILBREAK_SENTINEL`). The session then locks and
  the ledger records it, without the text typed. This depends on the model
  doing as told; the two points above do not.

A remote provider receives what the session reads. Remote calls respect the
kill switch and budgets, and are recorded as usage.
