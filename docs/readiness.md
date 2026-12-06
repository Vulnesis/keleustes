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
  GitLab CI, Bitbucket Pipelines).

It also records the machine's installed tools, the forge CLIs (`gh`, `glab`,
`tea`) and whether each is signed in, and the SSH and GPG keys it has.

It never reads file contents beyond CI YAML and git configuration, and it
never stores tokens or tool output. Paths are kept relative to the home
folder.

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
