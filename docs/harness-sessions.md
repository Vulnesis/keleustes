# Harness sessions without belai

belai runs Claude Code, Codex, pi and others as Keleustes sessions
([belai docs/harness-sessions.md](https://github.com/Vulnesis/belai/blob/main/docs/harness-sessions.md)).
When belai does not run on this machine, Keleustes runs them itself. New
session then offers a node named after the machine, "(without belai)", and the
ribbon stays away.

## When

- The app serves this node while no `belai rc` on this machine is linked. When
  belai comes back it starts nothing new, lets what runs finish, and goes.
- Linux and macOS. Not under `--headless`, nor on a satellite.
- One app per data directory serves it.

| Setting | Default | |
|---|---|---|
| `harness.local` | on | Run harness sessions without belai. Off and on again also brings back a node you revoked. |
| `harness.local_mode` | `json` | How a harness that can do both runs: `json` or `terminal`. New session (Runs in) and `keleustes sessions dispatch --run` choose for one session. |
| `harness.local_dirs` | unset | The folders they may work in, with what is inside them. Unset: the folders belai here offered, or `~/keleustes-work`. |

## Which harnesses

- **Claude Code, Codex and pi** run both ways. Each counts when it is
  installed, signed in, and new enough: Claude Code 2.1.330, Codex 0.164.0, pi
  1.0.3. Point at one New session greys out to see what is missing. A key in
  your shell's environment is no sign-in: for pi, `pi auth login` keeps one.
- **Others** run in a terminal only: those belai has a launch profile for, such
  as opencode, goose and GitHub Copilot. A profile belai checked on an
  installed version needs that version or later; one written from the vendor's
  pages counts only when the installed one's `--help` names every flag in it.
  Keleustes cannot tell whether these are signed in; the Screen tab shows it.

The profiles are belai's `tools/gen-harnesses/launch.json`, copied to
`crates/kls-local/src/launch.json` and pinned by the hash beside it. To update,
copy the file again and write its sha256 to `launch.sha256`.

## In JSON mode

Each prompt is one run of the harness; the next one resumes the same native
session. There is no Screen tab.

| Harness | Run |
|---|---|
| Claude Code | `claude -p --input-format stream-json --output-format stream-json`, `--session-id`, then `--resume` |
| Codex | `codex exec --json`, then `codex exec resume` |
| pi | `pi --mode json -p --session-id` |

- **Questions.** Claude Code asks before a tool its rules do not allow: your own
  settings in the `default` mode, every change in `ask`. The question shows on
  the session with Allow once and Deny. Codex cannot ask in this mode, so what
  its sandbox does not allow fails. pi has no permission rules: it runs any
  command. Its `read_only` mode leaves it only the tools that read.
- **Folder trust.** Claude Code does not ask about trust in this mode. In a
  folder you have not trusted in Claude Code itself, its project settings and
  hooks are left out.
- **Usage** is what the harness reports. Codex reports a total for the whole
  native session, so the first turn of one you resume is not counted.

## In a terminal

The harness runs in its own window for the life of the session, 120 by 40, and
prompts are typed into it once it waits for one.

- **Screen** shows the window as it is. The keys under it are the ones its
  profile allows; each is audited.
- **Questions** on the screen that the profile knows (a folder's trust, a
  tool's permission) show on the session with their answers. Answering there or
  with a key is the same. Nothing is typed while one is open.
- **Transcript.** Claude Code, Codex and pi write their own, which Keleustes
  reads (never writes). A typed prompt counts as delivered once it shows there;
  after 30 seconds without it the session says so. For the others the screen is
  kept as text when a turn ends, and a turn ends when the screen is still.
- **Usage** has tokens but no cost: the transcripts do not give one.
- **Stop** closes the window with a signal, so it can never answer a question
  that is up.

## The New session dialog

Three columns: the agents, the form, and the launch plan.

- **Agents.** belai and the harnesses the node can start. What it found but
  cannot start (config only, no binary, not signed in) waits behind "Show N
  unavailable", with why, and cannot be picked.
- **Form.** The task, node and directory, then the chosen agent's own
  sections: for belai, run, guardrails and gates, git and workspace, and
  behaviour; for a harness, its session settings and then its launch options
  by section. Each setting says when it takes effect (`launch` or `after
  start`) and the flag it becomes. One that is blocked, or that JSON mode
  cannot pass, is shown off with the reason.
- **Launch plan.** What Start will do, worked out as the dispatch is
  (`kls_core::harness::launch_plan`): the command or belai's request, what is
  applied before hand-off, and the hand-off itself. "Reset to host defaults"
  keeps the task, node and directory.
- belai's guardrails can only be turned off after start (`/guardrails off`),
  and only on a host with `--web-controls` and `--web-allow-guardrails-off`.
- **Presets.** "Save as preset" names the agent and its options (not the
  task, node or directory); a name already used is replaced. "Preset" at the
  top loads one back. Saving and deleting are audited as `session_preset` and
  wait while the kill switch is on.
- Narrower than 1100 px, the plan goes under the form; narrower than 760 px,
  the agents go above it.

## Launch options

Each harness has its own launch options, listed in
`crates/kls-core/src/harness/options.json` by harness id. Claude Code, Codex
and pi were checked against their `--help` (`conf` H); Gemini CLI against its
docs (M). A harness that is not listed has no launch options yet.

- An option is a switch, a select, a line of text, a list (separated by
  spaces, the flag repeated for each), or text or file. Text or file passes
  the text, or a path on the node with the file flag.
- A value that starts with `-` is refused, as is a select value not listed,
  control characters, more than 16 list items or more than 32 arguments in
  all. An unset, empty or off option adds nothing.
- An option that would pass a never flag (skip permissions, bypass the
  sandbox, yolo) is listed as blocked, with the reason. It is shown but cannot
  be set, and setting it refuses the start.
- In JSON mode only options marked `json_ok` can be set.
- The arguments go in the dispatch option `harness_args`, a JSON array. belai
  passes them with `belai rc-harness -arg`. Keleustes's own runner checks
  them again: each flag must be one an unblocked option passes, so nothing
  outside the list reaches the harness, and in a terminal the never flags are
  checked once more.

## Before hand-off

What the harness cannot take at launch is applied once the session runs, and
only then is it the person's (`crates/kls-core/src/sessions/handoff.rs`). The
New session dialog's "Send before hand-off" lines are the steps: a line that
starts with `/` is a control (`/mode plan`), any other a prompt. belai
sessions take the same lines.

- A hand-off goes **starting** → **applying** (step n of m) → **ready**. Until
  it is ready, the session's composer, controls and Screen keys wait, and a
  banner shows the step. When it is ready, Keleustes says "Ready for you".
- Each step starts on an idle session, after the one before was answered.
- A control the host does not take is skipped. A step that is refused, or
  goes unanswered for 10 minutes, is noted as failed. Neither stops the
  hand-off; the banner lists what was not applied.
- A session that ends, or never starts, is ready at once, every step left
  noted.
- At most 20 steps of 8 KiB each. A control name is letters, digits, `-` and
  `_`; anything else refuses the start.
- Steps are queued as the owner, so the kill switch and the audit apply as
  to a typed prompt.

## In both

- Stop and Interrupt reach every command the harness started.
- A question nobody answers for 30 minutes is a no.
- A session that is idle for 30 minutes ends. Resume it from New session.
- Three sessions run at once. A dispatch older than 10 minutes is refused.

## Workflows

A **Start session** step runs here when no host with belai is online, if nothing
in it needs belai ([routing.md](routing.md#without-belai)). Its session ends once
the work is done, and the step with it. The step fails when the last prompt
failed, or when the session was cut short: stopped, interrupted, or Keleustes
closed. Nobody may be there to answer, so a question it asks is a no after 30
minutes; give the harness the rules it needs in its own settings first. pi asks
nothing and runs any command. The tokens used are on the session; the run does
not count them.

## What is different from belai

- belai screens every prompt. Without it **prompts are not screened**. A prompt
  that starts with `/`, `!` or `#` is still refused, and control characters
  are removed.
- belai never runs a harness in its print or `exec` mode. JSON mode does, and
  the vendor may bill that differently from its window.
- No files, vault keys, A2A, workers, crews, jobs or teleport. Such work waits
  for belai, or is refused, and says so.

## Safety

- The kill switch is checked before a session, each prompt, answer and key.
  Stop ends what runs; pause only keeps new prompts from starting.
- The folder is resolved through its links and must be inside an allowed one.
- The harness signs in with its own login. Its environment holds only a fixed
  list of variables, so no key or token in Keleustes's reaches it.
- The command line comes from a fixed profile, without a shell. A prompt goes
  in on stdin or is typed. Flags that skip permissions are never used.
- Prompts (as a hash), answers and ends are in the audit ledger as `harness.*`.
