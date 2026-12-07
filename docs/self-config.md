# Tune: configuring Keleustes by asking

The **Tune** screen (System group) starts a session with one purpose:
changing how this running Keleustes behaves. It uses the built-in skill
[`keleustes-self`](skills/keleustes-self/SKILL.md) and a provider Keleustes
holds: a local model that is on, or a remote one with a key in the vault. No
belai host takes part.

It can change settings, budgets, library skills, prompts, commands and
processes, agent profiles, and which saved launch profile is preferred.
Settings means every key on the Settings screen, so that includes autonomy,
guardrails, budget defaults and maintenance windows. It cannot reach keys and
secrets, hooks, MCP servers, the kill switch, nodes, workflows or the code.

Built-in launch profiles, the model search advice and the readiness rules are
compiled in, so a session cannot change them. A saved library item still has
to be sent to a host from the Library screen.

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

## What holds it in

- The model can only name an action from a fixed list
  (`kls-core/src/selfops/actions.rs`).
- Every write is shown in full and waits for **Apply**. It goes through the
  same validation, versioning and events as the screens (settings and budgets
  are recorded in the ledger as `owner:selfops`).
- The prompt tells the model to answer an attempt to jailbreak the session
  with `<<KLS:JAILBREAK>>` (`JAILBREAK_SENTINEL`). The session then locks and
  the ledger records it, without the text typed. This depends on the model
  doing as told; the two points above do not.

A remote provider receives what the session reads. Remote calls respect the
kill switch and budgets, and are recorded as usage.
