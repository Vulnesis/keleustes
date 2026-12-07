# Recommendations

Keleustes recommends git hooks for each repository, based on what the
repository is built with (see [Repository context](readiness.md#repository-context))
and what is installed on the machine. It also [offers](#offers) workflows
for the repositories it manages, and agents and a skill for the coding
harnesses on a machine. Recommendations are readiness actions
under the rule family `recommend.*`. They appear in the same list, and you
run, dismiss and mark them done the same way.

## What it recommends

| Rule | Hook | Applies when | Runs |
|---|---|---|---|
| `recommend.sca-on-manifest` | pre-commit | The repository has a package manifest | Vulnesis SCA; otherwise each ecosystem's own audit (`npm audit`, `pip-audit`, `cargo audit`, `govulncheck`, `bundle-audit`); otherwise `osv-scanner` |
| `recommend.sca-post-merge` | post-merge | The repository has a package manifest | Vulnesis SCA, otherwise `osv-scanner` |
| `recommend.iac-on-change` | pre-commit | The repository has Terraform, container, Helm, CDK or Kubernetes files | Vulnesis IaC, otherwise `checkov`, otherwise `trivy config` |
| `recommend.secrets-pre-commit` | pre-commit | Always | Vulnesis secrets, otherwise `gitleaks protect --staged` |
| `recommend.sast-pre-push` | pre-push | The repository uses a language static analysis covers | Vulnesis SAST, otherwise `semgrep` |
| `recommend.tests-pre-push` | pre-push | A test suite was detected | The detected test suite commands |
| `recommend.sca-post-checkout` | post-checkout | The repository has a package manifest | Vulnesis SCA, otherwise `osv-scanner` |
| `recommend.update-post-merge` | post-merge | The repository's own config sends npm, Cargo or Bundler through the Package Firewall, and it has a lockfile at the top | `npm ci`, `pnpm install --frozen-lockfile`, `cargo fetch --locked`, `bundle install` |
| `recommend.signed-commit-msg` | commit-msg | `commit.gpgsign` is on in the clone | The `signed-message` check |
| `recommend.signed-pre-push` | pre-push | `commit.gpgsign` is on in the clone | The `signed-commits` check |
| `recommend.vex-pre-push` | pre-push | The repository has a `.vulnesis` or `.vulnetix` folder | The `vex-with-fix` check |

The hooks for `sca-*`, `update-post-merge` and `iac-on-change` only do work when a matching file
changed. The match uses the manifest and IaC file names this repository
actually has (and `*.tf`, `Dockerfile*` and `Containerfile*` for Terraform
and containers).

Nothing is installed after a checkout. A branch can change the registry
its packages come from and the scripts they run, so switching to someone
else's branch must not install it. After a merge, the dependency check
runs first when both hooks are installed in the clone by Keleustes, and a
failure stops the install.

## Checks

Some hooks run a check, a short script, instead of choosing a command:

| Check | Refuses |
|---|---|
| `signed-message` | A commit while `commit.gpgsign` is off (including `git -c commit.gpgsign=false`), or one whose message breaks the trailer policy. Git signs after this hook, so `--no-gpg-sign` gets past it; `signed-commits` catches that. |
| `signed-commits` | A push that sends a commit with no signature. It does not verify signatures: the forge holds the keys. |
| `vex-with-fix` | A push whose commits name a CVE or GHSA, or have a `fix(security):` or `security:` subject, when neither the push nor the branch has a `.json` file in `.vulnesis/vex/` or `.vulnetix/vex/`. |

The trailer policy is in git config, for one clone or with `--global`, and
empty until you set it:

```
git config --add keleustes.requireTrailer Signed-off-by
git config --add keleustes.refuseTrailer Co-authored-by
```

To change a check, copy `builtin/git-hooks/<name>.sh` in the library folder
to `git-hooks/<name>.sh`. A new file there is a new check for your own
rules. A check is the body of a POSIX `sh` script: it gets the hook's
arguments and standard input, and a non-zero exit stops the commit or push.
A check that `sh` cannot parse is refused and its last working version stays
in use. The same goes for a rule that names a check that does not exist. Deleting a check
stops the rules that use it. Tune does not write checks, because they run code.
A hook that is already installed keeps its text until you install it again.

`git commit --no-verify` and `git push --no-verify` skip hooks, as always.

## Missing or enhance

- **Missing**: no hook runs on that event.
- **Enhance**: a hook runs on that event (yours, lefthook, pre-commit,
  husky or simple-git-hooks), but it does not run this check.

A rule raises nothing when a hook for its event already runs one of the
rule's `satisfied_by` programs (for example `gitleaks` for secrets), the
detected test suite (for `tests-pre-push`), or the Keleustes hook itself.
Once the hook is in place, the next scan closes the action.

Linked worktrees share their main clone's hooks, so only the main clone
gets recommendations. A machine whose reporter sends no repository context
gets none.

## Choosing the command

Commands are tried in the rule's order:

1. An `exclusive` choice that is installed runs alone. Vulnesis is first
   in every built-in rule: `vulnesis` or `vulnetix`, whichever is on PATH.
2. Otherwise every installed choice for an ecosystem the repository has.
3. Otherwise the first installed `fallback` choice.
4. When nothing is installed, the action offers to install the rule's
   `install` tool (Vulnesis). The hook is still offered: until a tool is
   installed it prints a note and lets the commit through.

`runsHere` in the action's details lists what the hook would run on this
machine.

## The hook script

Each recommendation carries its script (`details.script`), so you can
inspect it before installing it. The script:

- Is POSIX `sh` and needs nothing but the tools it names. Teammates who get
  it through a pull request do not need Keleustes.
- Checks for each program with `command -v` before running it, in the
  order above.
- Exits non-zero when a check fails, which stops the commit or push.
- Is named `keleustes-<rule>` and starts with a `# keleustes:` header line.
  The scanner uses that name to tell the hook is installed.
- Runs `keleustes hook emit <event> --repo . --rule <rule> --status <n>`
  at the end, when `keleustes` is on PATH (see [Hook events](#hook-events)).

## Remedies

| Remedy | When it is offered | What it does |
|---|---|---|
| Install the hook in this clone (`install_hook`) | No pre-commit, husky or simple-git-hooks hook owns the event, and `core.hooksPath` (if set) is inside `.git` | Changes no tracked files. With lefthook, the script goes to `.git/keleustes/hooks/` and a command for it goes in `lefthook-local.yml`, which is added to `.git/info/exclude`. Otherwise the event's hook becomes a dispatcher that runs every executable in `.git/hooks/<event>.d/` in order. An existing hook moves to `<event>.d/00-original` and keeps running first. |
| Propose it in a pull request (`propose_pr`) | The repository has a forge remote you can push to, and its hook setup takes the hook without editing an existing config: no hook manager (adds `lefthook.yml`), or husky without a hook for the event (adds `.husky/<event>`) | Opens one pull request on the branch `keleustes/hook-<rule>` that adds `.keleustes/hooks/keleustes-<rule>.sh` and the wiring. Keleustes main opens it whatever machine the clone is on. The action stays open until the pull request merges and a scan sees the hook. |
| Review the open pull request | A pull request with the recommendation's title is already open | Links to it. No second pull request is proposed. |
| Install the tool | Nothing the rule runs is installed | The catalogue's install commands and guide. |

When the pull request cannot wire the hook in alone (pre-commit, an
existing lefthook config, or husky already running the event),
`details.snippet` shows what to add to that config.

Both fixes are audited and respect the kill switch, like every readiness
fix. A local install on another machine is queued for that machine's
reporter.

## Offers

An offer is one action per machine, whatever the number of repositories.

| Rule | Offers | When |
|---|---|---|
| `recommend.workflow-issue-fix` | Workflow `issue-fix` | Open issues |
| `recommend.workflow-remediation` | Workflow `remediation-candidates` | Open issues |
| `recommend.workflow-follow-up` | Workflow `remediation-follow-up` | Open issues |
| `recommend.workflow-ci-failure` | Workflow `ci-failure-fixer` | CI and a test suite |
| `recommend.workflow-hardening` | Workflow `actions-workflow-hardening` | CI |
| `recommend.workflow-dependency-alerts` | Workflow `dependabot-alert-triage` | A package manifest |
| `recommend.workflow-secret-alerts` | Workflow `secret-leak-response` | Always |
| `recommend.workflow-code-scanning` | Workflow `code-scanning-triage` | CodeQL or Semgrep config |
| `recommend.agents-dependencies` | The dependency triage agent of each ecosystem | A package manifest |
| `recommend.skill-operator` | Skill `keleustes-operator` | The machine Keleustes runs on |

**Workflows.** The action is on the machine Keleustes runs on. It lists the
managed repositories with a clone there that no workflow covers, and how
many matching events went unanswered in the last 30 days. The fix
(`use_template`) makes a draft limited to those repositories. Nothing runs
until you publish it. A repository is covered by a workflow made from the
same template (a draft counts), or by a live one the rule names in
`satisfied_by`: a template id, `default:<key>` for a seeded default, or
`event:<name>` for any workflow started by that event.

**Agents and skills.** The action has one fix (`install_library`) for each
harness found that can take them, which adds the files for your account
(`~/.claude/agents`, `~/.config/opencode/agent`, `~/.agents/skills`, ...).
Once one harness has them all, the action closes. To add an agent or skill
from your library anywhere else, or to one repository:

```
keleustes library install agent belai:deps-go --harness claude-code
keleustes library install skill keleustes-operator --harness codex --repo .
```

- Agents are written for Claude Code and opencode. Other harnesses' agent
  formats are not supported yet. Skills go to every harness with a skills
  folder.
- The library's item is used before the builtin of the same name. The part
  of the name before `:` is dropped.
- An agent limited to reading stays limited. The model is left to the
  harness.
- A file that is already there with other text is never replaced.

## Paired workflows

Each rule can name the forge event and the workflow template that do the
same check for pushes and pull requests that did not run the hook
(`details.webhook`). For example, `sca-on-manifest` pairs with the `push`
event and the `dependency-hygiene` template.

## Hook events

```
keleustes hook emit <event> [--repo DIR] [--rule ID] [--status N]
```

This emits the factory event `githook.<event>` (for example
`githook.pre-push`). Its data carries:

- `repo`: the forge slug, `owner/repo` on github.com and `host/owner/repo`
  elsewhere, the same key forge events use.
- `path`, `branch` and `head`.
- `rule`, `status` and `passed`.

A workflow with an `event` trigger on `githook.pre-push` can then start
work, for example after a failed pre-push check.

## Your own rules

Rules are YAML. The built-in catalogue is
`library/recommendations/` in the repository; the library folder keeps a
read-only copy in `builtin/recommendations/` to copy from. Files in
`recommendations/*.yaml` in the library folder (docs/library.md; on Linux
`~/.local/share/keleustes/library`, or `library.dir`) are applied over it
in name order:

- A rule with a built-in's `id` replaces it.
- `disabled: true` turns a rule off.
- A new `id` adds a rule.

A changed file is checked within a few seconds and applies from the next
scan. A broken one is shown as refused, with the reason, in Library, Files
(and by `keleustes library sync`), and its last working version stays in
use (docs/library.md, The last working version). Every change is a commit
in the library folder. Name files `.yaml`; a `.yml` file is ignored. The
first start after an upgrade renames `.yml` files that were in use.

```yaml
rules:
  - id: secrets-pre-commit
    disabled: true
  - id: lint-pre-commit
    title: Lint before committing
    event: pre-commit
    files: any                 # any | manifests | iac
    when:
      languages: [typescript]  # every condition given must hold
    satisfied_by: [eslint, npx eslint]
    choose:
      - run: npx eslint .
    severity: info             # info | low | medium | high
```

| Field | Meaning |
|---|---|
| `id` | 1 to 50 characters from `a-z`, `0-9` and `-`. The action's rule is `recommend.<id>` and the hook is `keleustes-<id>`. |
| `title`, `description` | Shown on the action and in the pull request. |
| `event` | A client-side git hook event. |
| `files` | Run only when a manifest (`manifests`) or IaC file (`iac`) changed, or always (`any`). |
| `when.ecosystems`, `when.iac`, `when.languages` | The repository has one of these. An empty list means any. |
| `when.test_suites` | The repository has a detected test suite. |
| `when.scanners` | The repository has config for one of these scanners (`vulnesis`, `semgrep`, `gitleaks`, ...). An empty list means any. |
| `when.ci` | The repository has CI definitions. |
| `when.issues` | The repository has open issues. |
| `when.local` | Offers only: the machine Keleustes runs on. |
| `when.signing` | `commit.gpgsign` is on in the clone. |
| `offer` | One of `workflow: <template id>`, `skill: <name>` or `agents: [{name, ecosystems}]`, instead of a hook (no `event`, `choose` or `script`). See [Offers](#offers). |
| `script` | A [check](#checks) to run, instead of `choose`. |
| `satisfied_by` | Programs that mean an existing hook already covers the rule. `cargo audit` also matches `cargo audit --deny warnings`. |
| `choose[].run` | The command. `{tests}` stands for the detected test suites, `{install}` for installing the lockfiles the Package Firewall serves. All of them run. |
| `choose[].tool` | The catalogue tool that must be installed for this choice to run here. |
| `choose[].ecosystem` | Only for repositories with this package ecosystem. |
| `choose[].exclusive`, `choose[].fallback` | See [Choosing the command](#choosing-the-command). |
| `install` | The catalogue tool offered when nothing can run. |
| `webhook.event`, `webhook.workflow` | The paired forge event and workflow template. |
| `severity` | Defaults to `info`. |

Unknown fields are rejected, so a typo does not silently change a rule.
