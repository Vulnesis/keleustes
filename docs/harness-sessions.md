# Harness sessions without belai

belai runs Claude Code, Codex, pi and others as Keleustes sessions
([belai docs/harness-sessions.md](https://github.com/Vulnesis/belai/blob/main/docs/harness-sessions.md)).
When belai does not run on this machine, Keleustes runs three of them itself:
Claude Code, Codex and pi. New session then offers a node named after the
machine, "(without belai)", and the ribbon stays away.

## When

- The app serves this node while no `belai rc` on this machine is linked. When
  belai comes back it starts nothing new, lets what runs finish, and goes.
- A harness counts when it is installed, signed in, and new enough: Claude Code
  2.1.330, Codex 0.164.0, pi 1.0.3. Point at one New session greys out to see
  what is missing. A key in your shell's environment is no sign-in: for pi,
  `pi auth login` keeps one.
- Linux and macOS. Not under `--headless`, nor on a satellite.
- One app per data directory serves it.

| Setting | Default | |
|---|---|---|
| `harness.local` | on | Run harness sessions without belai. Off and on again also brings back a node you revoked. |
| `harness.local_dirs` | unset | The folders they may work in, with what is inside them. Unset: the folders belai here offered, or `~/keleustes-work`. |

## How a session runs

Each prompt is one run of the harness in its JSON mode; the next one resumes
the same native session.

| Harness | Run |
|---|---|
| Claude Code | `claude -p --input-format stream-json --output-format stream-json`, `--session-id`, then `--resume` |
| Codex | `codex exec --json`, then `codex exec resume` |
| pi | `pi --mode json -p --session-id` |

- **Questions.** Claude Code asks before a tool its rules do not allow: your own
  settings in the `default` mode, every change in `ask`. The
  question shows on the session with Allow once and Deny. Not answered for 30
  minutes is a no. Codex cannot ask in this mode, so what its sandbox does not
  allow fails. pi has no permission rules: it runs any command. Its
  `read_only` mode leaves it only the tools that read.
- **Folder trust.** Claude Code does not ask about trust in this mode. In a
  folder you have not trusted in Claude Code itself, its project settings and
  hooks are left out.
- **Stop, Interrupt.** Both end the harness and every command it started.
- **Usage** is what the harness reports. Codex reports a total for the whole
  native session, so the first turn of one you resume is not counted.
- A session that is idle for 30 minutes ends. Resume it from New session.
- Three sessions run at once. A dispatch older than 10 minutes is refused.

## What is different from belai

- belai screens every prompt. Without it **prompts are not screened**. A prompt
  that starts with `/`, `!` or `#` is still refused, and control characters
  are removed.
- belai never runs a harness in its print or `exec` mode. This does, and the
  vendor may bill that differently from its window.
- No Screen tab, files, vault keys, A2A, workers, crews, jobs or teleport. The
  node refuses such work and says so.

## Safety

- The kill switch is checked before a session and before each prompt. Stop ends
  what runs; pause only keeps new prompts from starting.
- The folder is resolved through its links and must be inside an allowed one.
- The harness signs in with its own login. Its environment holds only a fixed
  list of variables, so no key or token in Keleustes's reaches it.
- The command line comes from a fixed profile, without a shell. A prompt goes
  in on stdin. Flags that skip permissions are never used.
- Prompts (as a hash), answers and ends are in the audit ledger as `harness.*`.
