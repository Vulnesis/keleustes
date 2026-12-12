# Keleustes

Run every coding agent you use, on every machine you own, from one desktop app.

Keleustes is the desktop Software Factory: a native Rust app that serves a fleet
of [belai](https://github.com/Vulnesis/belai) hosts. It starts and watches agent
sessions, routes work between agents and hosts, serves your own models, and turns
issues into pull requests. There is no account and no web console, and your data
stays on your disk. The name is the trireme officer who called the stroke for
every rower.

[Features](#features) · [Agents](#agents) · [Install](#install) ·
[Quick start](#quick-start) · [Development](#development) ·
[Contributing](#contributing)

## Features

| | |
|---|---|
| **Sessions** | Start an agent on any host, follow its transcript, answer its questions, send a prompt or stop it. Find sessions you started outside Keleustes on every host, then continue, move or delete them, or migrate one to another agent. |
| **Routing** | One queue picks the agent, model and host for each piece of work from plan limits, credit, budgets, free slots and hardware. Work nothing can take waits, and says why. [docs](docs/routing.md) |
| **Agent to agent (A2A)** | Agents message each other across hosts and harnesses. Announce to every live session and see who acknowledged. A blackout switch cuts it all off. |
| **Memory** | Notes agents share per repository or agent profile, synced between hosts, with their origin. Search every online host's knowledge index at once. |
| **Self-hosted models** | `kls-broker` runs llama.cpp, vLLM, Ollama, LM Studio, LiteLLM or any OpenAI-compatible server on your GPU machines. Find a Hugging Face model, see if it fits, launch it and offer it to every host. [docs](docs/local-llm.md) |
| **Forges** | GitHub, GitHub Enterprise, GitLab, Gitea, Forgejo and Codeberg, through `gh`, `glab` and `tea`. Keleustes never holds a forge token and never merges on its own. [docs](docs/forges.md), [webhooks](docs/webhooks.md) |
| **Workflows** | 42 templates, schedules, event triggers, gates and approvals. An issue can become several candidate pull requests, with VEX for security fixes. [docs](docs/remediation.md) |
| **Hooks** | Git hooks recommended for what each repository is built with, installed in your clone or proposed in a pull request. Agent hooks and MCP servers install from the library. [docs](docs/recommendations.md) |
| **Library** | Agents, crews, skills, prompts, hooks, MCP servers and workflows as files in a git folder. Search public catalogues, with a risk scan before import. A bad edit never replaces the last working version. [docs](docs/library.md) |
| **Tune** | Ask Keleustes to change itself: settings, budgets, workflows, agents, hooks, MCP servers, and the products on your hosts. You see each change and apply it. Offer an improvement back to everyone. [docs](docs/self-config.md) |
| **Control** | Budgets, a sealed key vault, checkpoints you can answer from [chat](docs/chat.md), [readiness checks](docs/readiness.md), a hash-chained audit ledger and a kill switch. |

## Agents

Each host reports the coding agents it finds. belai runs the agent's own
interactive TUI, types your prompts into it and mirrors its native transcript, so
it keeps its own login, settings and rules. Beside belai's own agents, Keleustes
knows 48 agent CLIs:

| Support | Agents |
|---|---|
| **Start** (7), checked against a real install | Antigravity CLI, Claude Code, Codex, GitHub Copilot CLI, Goose, opencode, Pi |
| **Start** (18), once the host confirms the installed version has the flags it needs | Aider, Augment, Cline, CodeBuddy, Continue, Crush, Cursor, Factory Droid, Gemini CLI, Hermes Agent, Kilo Code, Kimi Code CLI, Kiro, Letta Code, OpenHands, Qoder, Qwen Code, Rovo Dev |
| **Detect** (23), listed but not started until their launch profile is verified | AdaL, Amazon Q Developer, Amp, Autohand Code, Codebuff, Command Code, Deep Agents, Dexto, ForgeCode, g3, gptme, IBM Bob, iFlow CLI, Junie, Kode, Mistral Vibe, Nanocoder, Neovate, Octofriend, OpenClaw, Snowflake Cortex Code, Tabnine CLI, VT Code |

- Desktop apps (AiderDesk, Antigravity, Trae, Trae CN, Warp, Windsurf, Zed) are
  detected, not driven.
- These sessions run on Linux and macOS hosts.
- Claude Code, Codex, Pi, Goose and opencode sessions can move between hosts in
  their own format, or migrate to another of these agents or belai.
- Deleting a session from a host needs `belai rc --keleustes-manage=config` there.
- An agent uses its own login unless you hand it a key from the vault.

How it works, and how to add one:
[belai docs/harness-sessions.md](https://github.com/Vulnesis/belai/blob/main/docs/harness-sessions.md).
Without belai, Keleustes runs Claude Code, Codex and pi on this machine itself:
[docs/harness-sessions.md](docs/harness-sessions.md).

## Install

| Method | Platforms | Command |
|---|---|---|
| Shell installer | Linux, macOS | `curl -fsSL https://raw.githubusercontent.com/Vulnesis/keleustes/main/install.sh \| sh` |
| Homebrew | macOS, Linux | `brew install vulnesis/tap/keleustes` |
| Scoop | Windows | `scoop bucket add vulnesis https://github.com/Vulnesis/scoop-bucket; scoop install keleustes` |
| Nix | Linux, macOS | `nix profile install github:Vulnesis/keleustes/release` |
| NixOS | Linux | `services.keleustes.enable = true;` (headless) |
| Binary | All | [GitHub Releases](https://github.com/Vulnesis/keleustes/releases/latest) |

Builds cover Linux and macOS on amd64 and arm64, and Windows on amd64. On Linux
the window needs GTK 3, and the tray needs libayatana-appindicator. The installer
checks each download's SHA-256 and, with `cosign` on `PATH`, its SLSA provenance.

Keleustes, its broker, belai and the Vulnesis CLI update in the background,
each through the method it was installed with. You choose when to relaunch:
[docs/updates.md](docs/updates.md). Options, verification and the NixOS module:
[docs/install.md](docs/install.md).

## Quick start

1. Run `keleustes`. It installs belai, the Vulnesis CLI and the model broker if
   they are missing, joins this machine as the first host and serves others on
   port 7443. **Fleet → Add node → This host** changes the options they run with.
2. Open **Sessions → New session**, pick an agent and a folder, and write a prompt.

**Add another host.** Choose **Fleet → Add node → Remote host**, set the
options, choose **Create token** and paste the copied command on that host. It
installs, joins and starts belai, the model broker or both. By hand, run
`keleustes token new --label build-box`, then on that host:

```sh
belai connect kls1.…             # the single-use token
belai rc --dir ~/src/project     # take sessions for this folder
```

**Add a model machine.** Install the broker there, and create its token with
`keleustes token new --broker`:

```sh
curl -fsSL https://raw.githubusercontent.com/Vulnesis/keleustes/main/install.sh | sh -s -- --broker --install-dir ~/.local/bin
kls-broker join                  # paste the token, then Ctrl-D
kls-broker service install
```

**Work from a shell**, beside the running app:

```sh
keleustes sessions harnesses build-box           # agents found on a host
keleustes sessions dispatch --node build-box --harness codex \
  --cwd ~/src/project --prompt "fix the flaky test"
keleustes sessions transcript <session-id> --follow
keleustes sessions prompt <session-id> "now add a regression test"
keleustes sessions scan --all                    # find agents' sessions on every host
keleustes sessions native --all                  # list them, with the keys to use
keleustes sessions migrate <node> <key> --to-harness codex
keleustes sessions delete <session-id>           # a preview; --yes deletes for good
keleustes route list                             # what is waiting, and why
keleustes forge login --kind gitlab
keleustes --headless                             # serve without a window
```

`keleustes --help` lists the rest. Agents can drive the CLI too: `--json` prints
one envelope, described by `keleustes contract`, and there is an
[operator skill](docs/skills/keleustes-operator/SKILL.md).

**Your data** is in `~/.local/share/keleustes` on Linux, the platform's data
directory elsewhere, or `--data DIR`. It holds the SQLite database, the local CA,
teleport bundles and the library folder. Use Postgres with
`--database-url postgres://…`. The vault's master key is in the OS keyring, or a
[file, PEM key or TPM](docs/install.md#vault-key-backends). Closing the window
keeps Keleustes serving from the tray.

**How hosts connect.** A join token pins the server's key and works once. The
local CA then issues the host a client certificate, and everything after that is
mutual TLS 1.3. Hosts dial Keleustes, and commands sent while one is away are
replayed when it returns. Protocol:
[belai docs/keleustes.md](https://github.com/Vulnesis/belai/blob/main/docs/keleustes.md).

## Development

You need Rust 1.95 or newer, [`just`](https://github.com/casey/just) and `protoc` 3.15 or
newer. Linux also needs `pkg-config` and the GTK 3 and D-Bus headers
(`libgtk-3-dev libdbus-1-dev` on Debian and Ubuntu). `nix develop` provides the
toolchain, `protoc` and GTK.

```sh
just run        # open the app from source
just headless   # serve without a window
just broker     # the model broker from source
just check      # fmt, clippy -D warnings, tests: the same gate as CI
just e2e        # real belai against a real headless Keleustes (needs Go and ../belai)
just forge-live # Gitea and Forgejo in containers
just package    # installers for this platform (needs cargo-packager)
```

Tests use SQLite. Set `KLS_TEST_POSTGRES_URL` to add Postgres; those tests share
one database, so run them with `cargo test --workspace -- --test-threads=1`. Pass
`--data DIR` to `just run` to keep a development copy away from your own data.

| Crate | Role |
|---|---|
| `kls-app` | The `keleustes` binary: window, headless, CLI, deep links, packaging |
| `kls-ui` | egui screens and theme |
| `kls-core` | Domain: sessions, board, memory, A2A, library, Tune, audit, settings, events |
| `kls-store` | SQLite and Postgres store, with migrations for each |
| `kls-proto`, `kls-node` | Node protocol (`proto/`), local CA, join tokens, gRPC services |
| `kls-router` | Picks the harness, model and host for each piece of work |
| `kls-engine` | Workflows: graph, validation, dry run, executor, schedules, templates |
| `kls-forge` | Forges through their CLIs, webhooks, chat replies, conflicts, delivery |
| `kls-scan`, `kls-readiness`, `kls-recommend` | Scan machines and repositories, raise actions, recommend hooks and workflows |
| `kls-libsearch`, `kls-builtin` | Search and convert public library items; the library files Keleustes ships |
| `kls-broker`, `kls-llm-presets` | The `kls-broker` binary; model server presets, launch profiles and sandbox |
| `kls-vault` | Provider keys sealed with XChaCha20-Poly1305, and grants to hosts |

## Contributing

- **Share a library file without writing Rust.** Use **Library → Files → Propose
  to Keleustes**, or ask Tune. Rules, launch profiles, agents, skills and workflows
  go in [library/](library/README.md).
- **Add or verify an agent.** Launch profiles are in belai, in
  [`tools/gen-harnesses/launch.json`](https://github.com/Vulnesis/belai/blob/main/tools/gen-harnesses/launch.json).
  The 23 detect-only agents above are a good place to start.
- **Change the code.** Branch from `main`, run `just check` and open a pull
  request. Its title becomes the commit, so write it as a
  [conventional commit](https://www.conventionalcommits.org), such as
  `fix(router): …`. Update the page in `docs/` that describes what you changed.

Every feature records where a change came from, writes to the audit ledger, and
obeys the kill switch and the A2A blackout, with tests that prove it. Those rules
and the code conventions are in [docs/WORKSTREAMS.md](docs/WORKSTREAMS.md).

## License

[Apache-2.0](LICENSE)
