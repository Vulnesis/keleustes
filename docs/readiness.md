# Readiness

Readiness checks what a machine needs before the factory can work there, and
turns every gap into an action you can fix, dismiss, or mark done.

## What it checks

At start, and then every 30 minutes, Keleustes walks the folders it is told
to scan (your home folder by default). It finds every git repository and
records:

- branches, HEAD, and remotes;
- open pull requests and issues on each remote;
- the author identity and signing configuration;
- the last 20 commits (author, and whether each is signed);
- the tools the CI files name (GitHub Actions, Gitea and Forgejo workflows,
  GitLab CI, Bitbucket Pipelines);
- what the repository is built with (see [Repository context](#repository-context)).

It also records the machine's installed tools, the forge CLIs (`gh`, `glab`,
`tea`) and whether each is signed in, the SSH and GPG keys it has, and its
[firewall and cloud wiring](#machine-context).

It never stores tokens, tool output or file contents, and it opens only the
files listed under [What is read](#what-is-read). Paths are kept relative to
the home folder.

## Repository context

For each repository, from file names alone unless listed under
[What is read](#what-is-read):

| Fact | Detected from |
|---|---|
| Languages | File extensions, top 12 by file count. |
| Manifests and lockfiles | belai's manifest table (`internal/depwatch`, the same table the Vulnesis CLI parses), vendored as `crates/kls-scan/src/context/belai_detectors.json`. Each has a path, the CLI's manifest type, an ecosystem, and whether it is a lockfile. |
| IaC | Terraform, Dockerfile/Containerfile, Compose, Helm, Kubernetes manifests, CDK (`cdk.json`), Pulumi, Serverless, Kustomize, Bicep, CloudFormation (including `samconfig.toml`), Ansible, Wrangler. |
| Test suites | belai's marker rules: justfile `check`/`test` recipes, Makefile, `go.mod`, `Cargo.toml`, `pyproject.toml`, a `package.json` `test` script (jest, vitest or mocha from their configs), rspec or rake, Gradle and Maven wrappers, .NET projects. Root of the repository only. |
| Linters | Checked-in rule files: golangci-lint, ruff, rustfmt, clippy, rubocop, and ESLint when a `lint` script runs it. |
| Security scanners | Checked-in config for Semgrep, gitleaks, Trivy, CodeQL, Dependabot, Renovate, Snyk, Checkov, hadolint, Grype, OSV-Scanner, cargo-deny, cargo-audit, Bandit, TFLint, KICS, tfsec, TruffleHog, and `.vulnesis/` or `.vulnetix/` for the Vulnesis CLI. |
| Git hooks | `core.hooksPath`, active (executable, not `.sample`) scripts in the hooks directory, and the hook managers configured: lefthook, pre-commit, husky, simple-git-hooks. Each hook is an event, its source, and the programs it runs. |
| Clouds | Terraform providers, IaC kinds (CDK and CloudFormation mean AWS, Wrangler means Cloudflare, Kubernetes and Helm mean Kubernetes) and deploy files (`fly.toml`, `vercel.json`, `app.yaml`, ...). |
| Package Firewall | Repo-level registry config (`.npmrc`, `.yarnrc.yml`, `pip.conf`, `uv.toml`, `.cargo/config.toml`, `nuget.config`, `.bundle/config`) that names the firewall. |

A repository's walk stops at 2,000 files or 5 seconds, breadth first, so the
top of the tree is always seen. It skips build output, dependency folders
and nested repositories (those get their own entry). A cut walk is marked
`truncated`.

The context also yields the repository profile the workflow engine's
trigger conditions match (`signals`, `packageManagers`, `languages`), so a
local clone matches without the forge's file listing.

A reporter that does not send a context yet (an older belai) keeps the last
one stored for that repository.

## Machine context

| Fact | Detected from |
|---|---|
| Package Firewall | User-level registry config the CLI's `package-firewall` command writes (`~/.npmrc`, `~/.config/pip/pip.conf`, `~/.config/uv/uv.toml`, `~/.cargo/config.toml`, `~/.m2/settings.xml`, NuGet, Composer, ...) that names the firewall. Kept as ecosystem names. |
| AI Firewall | AI client config the CLI's `ai-firewall` command writes (Claude Code, Codex, Continue, Aider, shell rc files) that names the gateway. Kept as client names. |
| Clouds | CLI config present: `~/.aws/config`, gcloud configurations, Azure profile, `~/.kube/config`, Wrangler, doctl, fly, hcloud, OCI, Pulumi, Terraform Cloud. Kept as cloud names; never profiles, accounts or keys. |
| Coding harnesses | A harness's folder in your home (`~/.claude`, `~/.codex`, ...; belai's table, vendored as `crates/kls-scan/src/harnesses.json`). Kept as its name and the names of your agents and skills there, never their text. |
| Products | The Vulnesis CLI, Package Firewall, AI Firewall and sensor, from the inventory a belai host on the machine sends: state, version, and the ecosystems or clients each is on for. |

## Forge facts

Keleustes asks the forge about up to 25 remotes per run: open pull requests
and issues, whether the default branch is protected, and whether you may
push. Where you are an administrator it also lists the repository's
webhooks. It keeps each one's host, events and state, never the full
address, because some services put a credential in it.

## What is read

Besides git configuration and CI YAML, these files are opened, and only the
named markers are kept:

- hook scripts and hook manager configs (`lefthook.yml`,
  `.pre-commit-config.yaml`, `.husky/*`): the programs each command runs;
- `package.json`: script names (`test`, `lint`) and the `simple-git-hooks`
  commands;
- justfiles: recipe names;
- Terraform files up to 256 KiB: provider names;
- the first 4 KiB of YAML files up to 64 KiB: whether top-level
  `apiVersion` and `kind`, `services:` or `AWSTemplateFormatVersion` appear;
- the registry and AI client config files listed above: whether they name
  the Package Firewall (`packages.vulnes.is`) or the AI Firewall
  (`guardrails.vulnes.is`), or their older `vulnetix.com` names.

## Rules

| Rule | Raises an action when |
|---|---|
| `forge.cli` | The CLI for a remote's forge is missing or not signed in. |
| `forge.unreachable` | Keleustes itself cannot reach a forge the remotes use. |
| `forge.unsupported` | A remote is on Bitbucket (detected and flagged only). |
| `tools.missing` | A tool CI runs is not installed. It is ready when installed, or when `act` / `gitlab-ci-local` and Docker or Podman are. The action lists every way to make it ready. |
| `tools.runner` | Steps can only run under the CI system's own runner. |
| `identity.missing` / `identity.unverified` | `user.name` or `user.email` is unset, or the email is not verified on your forge account. |
| `signing.off` / `signing.no_key` / `signing.not_on_forge` / `signing.allowed_signers` | Commit signing is off, has no key, the key is not registered on the forge as a signing key, or local verification has no allowed signers file. |
| `history.signatures` | Recent commits carry bad signatures, or your latest commit is unsigned. |
| `slsa.level` | A project you can push to is below the SLSA build level set in **Settings → Readiness** (L2 by default), has an unprotected default branch, or has few signed commits. One action per project, however many clones you have. |
| `ingress.address` | [Webhooks](webhooks.md) are on and the public address is a private, local or carrier-grade NAT one, while a managed repository is on a public forge. |
| `ingress.drift` | A webhook Keleustes added was deleted, edited or pointed elsewhere on the forge, or your settings changed since. |
| `ingress.permission` | Adding a webhook was refused: the sign-in lacks a scope, or only an administrator may. The action can open an issue that asks one. |
| `ingress.unreachable` | GitHub or GitLab reports that deliveries of a webhook Keleustes added fail. Gitea and Forgejo do not report this. |

Recommendations are rules too: `recommend.*` actions suggest git hooks
(dependency, IaC, secrets and static analysis checks, and the test suite)
chosen from each repository's context and the tools installed. See
[Recommendations](recommendations.md).

### Changing a rule

Files in `readiness/*.yaml` in the library folder ([The library as
files](library.md)) change how a rule in the table above reports. What it
looks for stays in the app.

```yaml
rules:
  - id: forge.unsupported
    disabled: true
  - id: signing.off
    severity: medium
    title: "{title} (release policy)"
    why: Releases are only cut from signed commits.
    docs: https://example.com/signing
  - id: slsa.level
    thresholds:
      signed_percent: 50
```

| Field | Meaning |
|---|---|
| `disabled` | `true` turns the rule off. Its open actions close as `rule_off`, not as fixed, and reopen if you turn it back on and the gap is still there. |
| `severity` | `info`, `low`, `medium` or `high`, for everything the rule finds. |
| `title` | Replaces the title. `{title}` is the rule's own title, `{subject}` what it is about and `{repo}` the repository path (empty for the whole machine). |
| `why` | Replaces the explanation. |
| `docs` | An `https://` link, offered beside the rule's own remedies. |
| `thresholds.signed_percent` | `slsa.level` only: the percent of recent commits that must be signed (80). |

- A field you leave out keeps its value. Files apply in name order over the
  ones Keleustes ships (`library/readiness/` in the repository, copied to
  `builtin/readiness/`).
- A change applies from the next scan.
- An unknown rule, field or threshold is refused, and the last working
  version of the file stays in use.
- `recommend.*` rules are changed in `recommendations/` instead.

### Your own rules

The same files can add rules. A new rule's id starts with `custom.`, and it
needs a `title` and a `when`. Every condition under `when` must hold.

```yaml
tools:
  - id: buf-cli
    program: buf
    label: Buf
rules:
  - id: custom.buf
    title: Install Buf
    severity: low
    why: We lint protobuf with it before pushing.
    when:
      tool_missing: buf-cli
      languages: [protobuf]
    remedies:
      - label: Install with Homebrew
        command: brew install buf
  - id: custom.work-email
    title: "{repo} commits with a private address"
    when:
      git_config: {key: user.email, not_ends_with: "@example.com"}
      languages: [go]
```

| Condition | Holds when |
|---|---|
| `tool_missing` | The machine does not have this tool: one Keleustes already looks for, or one under `tools` in the same file. |
| `git_config` | The repository's `key` compares as given with one of `is`, `is_not`, `ends_with` and `not_ends_with`, ignoring case. An unset key is empty. Keys: `user.name`, `user.email`, `commit.gpgsign`, `tag.gpgsign`, `gpg.format`, `gpg.ssh.allowedSignersFile`. |
| `languages`, `ecosystems` | The repository uses one of them. |
| `files` | The repository has one of them among the files a scan records: package manifests, infrastructure files, CI definitions, and scanner and linter configs. A name matches in any folder, a path with `/` matches whole, and `*` may stand at either end. |

- A rule with `tool_missing` opens one action for the machine and lists the
  repositories. Any other rule opens one for each repository.
- `severity` is `info` unless you set it. `why` and `docs` work as above. A
  title takes `{subject}` and `{repo}`.
- Remedies are commands to copy. Keleustes never runs them.
- A tool under `tools` is looked for on `PATH` and never run, so it has no
  version. `program` is a bare name. Up to 50 are looked for.
- Other machines get the list with their next heartbeat and are asked for one
  scan. Until a machine has looked, the rule does not say the tool is missing.
  A broker or satellite from before this feature never looks, so update it.
- Removing a rule, or turning it off, closes its open actions as `rule_off` at
  the next scan.

## Actions

An action is opened once. Later scans refresh it silently, so you are
notified only when something new appears. One desktop notice summarises
each scan that finds new or reopened actions. It honours **Notifications →
New readiness actions**, Mute, and quiet hours.

- **Fixed** gaps are marked done by the next scan.
- **Mark done** checks first. If the gap is still there, the action stays
  open, its details refresh, and the problems are shown.
- **Dismiss** keeps an action out of the way while its gap persists.
- **Run** applies a one-click fix on this machine (for example: generate an
  SSH signing key, turn signing on, register the key with `gh`/`glab`, set
  an allowed signers file), then checks the action. Every fix is audited and
  respects the kill switch.
- When every clone of a repository is deleted, its actions close as `gone`.
- When a rule is turned off, its open actions close as `rule_off`.

## Command line

```
keleustes readiness scan [--all]        # scan this machine (and ask every machine)
keleustes readiness list [--state open|done|dismissed|all] [--machine KEY] [--repo PATH]
keleustes readiness show ID             # details and numbered remedies
keleustes readiness fix ID N            # run remedy N here, then check
keleustes readiness done ID             # check, then close (exits non-zero if still open)
keleustes readiness dismiss ID [--undo]
keleustes readiness repos [--machine KEY]
keleustes readiness hosts
keleustes hook emit EVENT [--repo DIR]  # what generated git hooks call (recommendations.md)
```

## Settings

All of these are under **Settings → Readiness**:

| Key | Default | |
|---|---|---|
| `readiness.on_startup` | `true` | Scan at start. |
| `readiness.roots` | `~` | Folders to scan. |
| `readiness.excludes` | | Folder names or paths to skip, besides build output and caches. |
| `readiness.max_depth` | `6` | How deep to walk. |
| `readiness.commit_window` | `20` | Recent commits checked per repository. |
| `readiness.interval_min` | `30` | Minutes between scans. |
| `readiness.budget_s` | `30` | Seconds a walk may take (a walk that runs out never retires repositories). |
| `readiness.stale_after_days` | `7` | Days without a report before a machine is stale. |
| `security.slsa_min` | `2` | SLSA build level to aim for. |

Forge lookups are spread across scans: at most 25 projects per scan, and none
again within 15 minutes. A machine with hundreds of clones never spends the
forge's hourly quota at once.

## Several machines

Every machine has one owner: the highest-priority reporter running on it.
The order is:

1. Keleustes;
2. a headless Keleustes (satellite or shared database);
3. `kls-broker`;
4. belai.

The other reporters only send heartbeats. belai, for example, never walks a
home folder that Keleustes already scans. Machines are matched by a key
derived from the OS machine id and the user, so every reporter on a machine
lands on the same record. When the owner stops reporting (no report within
three heartbeat intervals), the next reporter takes over and is asked for a
full report.

Reporters on other machines use the `Host.Readiness` call over the node link:

- They send a short heartbeat every 20 seconds, carrying the digest of their
  last report.
- When the digest differs from main's copy, main asks for a full report.
- The heartbeat's reply carries main's scan settings (roots, excludes,
  depth, commit window), plus any rescans and fixes queued for that machine.
  So **Mark done** and **Run** on main check and fix a remote machine within
  seconds.
- A report missing some folders, or covering only some repositories,
  never retires anything.
- Reports that arrive late or out of order are ignored.

### Fleet nodes

A Fleet node's Repos tab reads the machine it runs on. That is the machine a
reporter with the node's id reports. Failing that, it is the only scanned
machine with the node's hostname; two machines with one name match neither.
Each repository shows its upstream (the `origin` remote, else the first), its
branch, its signing key (`SSH <algorithm>` or `SSH <file>` for `gpg.format
ssh`, `GPG <last 8>`, `X.509 <last 8>`, or none), and whether
`commit.gpgsign` and `tag.gpgsign` are on. Each one says `global` when your
global config sets it and `repo` when only the repository does. **Rescan**
scans this machine at once, or asks another machine to scan.

### Clones on the Repositories screen

The Repositories screen's Machines list shows every scanned machine and
every Fleet node, with the clones the scan found merged by path with the
repositories belai offers. A node no scan covers lists belai's repositories
alone, and its Rescan asks belai for a new inventory. Each clone links to a
forge repository through its forge remote, or says why it cannot: Upstream,
Forge not connected, or Local only ([Forges](forges.md#clones-and-forges)).
Only a linked clone has a managed switch, and it is the forge repository's.

A remote through an SSH host alias (`git@github-work:acme/api.git`) links
like the host it stands for. The scan here resolves the alias with
`ssh -G`; belai does the same on its machine and reports the real host,
which Keleustes keeps for an SSH URL.

### A headless Keleustes on another machine

There are two ways to report to main:

- **Satellite.** On main, run `keleustes token new --satellite`. On the
  other machine, run `keleustes join` (paste the token), then
  `keleustes --headless --satellite`. It reconnects on its own, and stops
  when main revokes it.
- **Shared database.** Run `keleustes --headless --database-url
  postgres://…` against main's database. It writes its own machine's
  report directly, and picks up rescans and fixes queued for it every 10
  seconds.

### Fixes on other machines

**Run** on another machine's action queues the fix with a rescan. That
machine's reporter runs it and reports the result:

- Only a fixed set of fixes runs: key generation, `git config`, key upload
  and the allowed signers file.
- Their arguments are checked; nothing starting with `-` is accepted.
- Set `KELEUSTES_READINESS_FIXES=off` on a machine to refuse fixes there.
- belai never runs fixes. It answers with the command to run.

Revoking a node archives its machine's actions, unless another reporter
still covers that machine. A machine that stops reporting goes stale: its
actions stay, but they are left out of the counts and notices.

## Workflow steps that need tools

A step can name what it needs on the host that runs it:

```json
{ "needs": ["semgrep", "gh@github.com"] }
```

Each entry is either a tool id (`semgrep`, `trivy`, `cosign`) or a
signed-in forge CLI (`gh@github.com`). The step goes to a node whose machine
has every entry ready. A tool counts as ready when it is installed. Tools
that CI runs from an image also count as ready through `act` or
`gitlab-ci-local` with a container engine. Nodes with no readiness facts
are used only when no node is known to be ready. When every node lacks
something, the step waits, as it does when no host is free, and the message
names what is missing. Validation warns about entries Keleustes does not
know.
