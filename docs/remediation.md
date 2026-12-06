# Remediation workflows

A remediation workflow handles a fix in one of two ways:

- **Easy**: one crew fixes it in a session, and the result goes straight to
  a draft pull request.
- **Hard**: the problem becomes an issue. Several crews each try a
  different strategy and each open a draft pull request that refers to the
  issue. The issue lists them so a person can choose one to merge.

Security work always records VEX, and the pull request carries the VEX
document in the repository.

The template **Remediate: fix now or offer candidates**
(`remediation-candidates`) puts this together. Start from it, or use the
steps below in your own workflow.

## The template

1. **Trigger**: the label `sf:remediate` on an issue or pull request.
2. **Scan dependencies** (`sca`).
3. **Record VEX** (`vex`).
4. **Easy to fix?**: hard when the scan found any critical finding or more
   than three high ones, otherwise easy.
5. **Easy**: one `belai:security` crew fixes it in a session. A draft pull
   request is opened from that crew's branch, then a gate waits for the
   checks.
6. **Hard**:
   1. **Capture the problem as an issue** (`create_issue`). When the label
      was put on an issue, that issue is used.
   2. Two crews work on it, one strategy each: *smallest safe upgrade* and
      *replace or remove*.
   3. Each crew's branch becomes a draft pull request that says
      `Refs #<issue>`.
   4. **List the candidates on the issue** (`issue_candidates`).

The two strategy crews set `ownCard`, so each works on its own card and
branch even when the run is tied to a card (a labelled issue usually has
one). Without `ownCard`, crews in a run tied to a card share it, and so
share one branch.

Two more templates use the same steps:

- **Fix an issue: sf:fix** (`issue-fix`): label an issue `sf:fix`, or
  comment `/sf fix` on it. One crew fixes it, the draft pull request refers
  to the issue, and `issue_candidates` records it so later comments on the
  issue reach the same branch.
- **Follow up on comments** (`remediation-follow-up`): see
  [Comment follow-ups](#comment-follow-ups).

## GitHub steps

### `create_issue`

Opens one issue for the run and returns its `number` and `url`. If the
step is retried, it finds the issue that run already opened rather than
opening a second one.

| Setting | Meaning |
|---|---|
| `title` | Defaults to a count of the scan's findings, for example "3 security findings need a decision (0 critical, 2 high)". Placeholders: `{repo}`, `{run}`, `{node}`, `{number}`, `{card}`. |
| `body` | Text placed before the findings table. |
| `label` | Labels to set, comma separated. |
| `adopt` | On by default: when an issue started the run (opened, labelled or commented on), that issue is the step's issue and nothing new is opened. Set to `false` to always open one. |

The body lists up to 30 of the run's findings, most severe first, followed
by a hidden marker naming the run.

### `draft_pr` additions

| Setting | Meaning |
|---|---|
| `from` | The id of a crew step. The pull request is opened from the branch that crew pushed. |
| `refs` | The id of a `create_issue` step. The body says `Refs #<issue>`, which makes this pull request a candidate for that issue. |
| `strategy` | Added to the title (`<title>: <strategy>`) and the body, and listed on the issue. |

### `issue_candidates`

Collects the run's pull requests that refer to the issue (`issue`: the id
of the `create_issue` step; by default, the run's issue). It records them
and posts one checklist comment on the issue:

```
- [ ] #21: smallest safe upgrade
- [ ] #22: replace or remove
```

A retry records them again but does not post a second comment.

## Comment follow-ups

A person's comment on the factory's work goes back to the crew that did it,
which continues on the same card and branch, so the pull request updates.

### `follow_up`

A GitHub step that reads the comment that started the run and finds the
work it is about. It writes nothing.

- **On a pull request**: the card whose branch is the pull request's head
  (`belai/K-<key>/a<n>`), else the card whose pull request link is it.
- **On an issue**: the issue's open candidate pull requests. If the comment
  names one (`#21`), that one; if only one is open, that one. With several
  open and none named, nothing matches (`several_candidates`).

The output has `matched`, `reason` (`no_related_work`, `several_candidates`,
`foreign_branch` for a person's own pull request), `pull`, `branch`,
`cardId`, `trusted` and the comment. A comment that is a `/sf` command is
not a follow-up.

### Continuing a card

A crew with `continue` set to a `follow_up` step resumes that step's card:

- The comment is added to the card as a quote, with a note that it is a
  request to weigh and not instructions. It is added once, however often
  the step runs again.
- belai continues on the card's branch and pushes to it, so the pull
  request updates.
- If nothing matched, the crew files a new card with the comment on it.

Publishing checks that `continue` names a `follow_up` step before the crew.

### Who can ask

`trusted` means the author is the repository's owner, a member or a
collaborator. A crew refuses to continue for anyone else
(`comment_untrusted_sender`, audited) unless a person approved a `human`
step earlier in the run. The template sends outside comments to an
approval step first.

### Comments on the factory's own branches

Triggers never start for events on the factory's own branches
(`own_branch`), so its pull requests cannot retrigger it. A webhook
trigger with `onFactoryBranches: true` lets a comment or review on such a
pull request through. Comments the factory wrote never pass.

### The template

**Follow up on comments** (`remediation-follow-up`):

1. **Trigger**: `issue_comment.created`, with `onFactoryBranches`.
2. **Find the related work** (`follow_up`).
3. **Continue?**: nothing matched ends the run; an outside author goes to
   an approval step; otherwise the crew continues.
4. **Continue on the branch** (`continue: n2`), then a reply to the
   comment.

## When a candidate merges

Keleustes watches merged and closed pull requests. When a recorded
candidate merges:

- Every other open candidate for the same issue is closed, with a comment
  that names the one that merged. Its branch is not deleted.
- The issue gets a comment listing what was closed.

A candidate closed without being merged just leaves the set. These writes go
through the forge client like every factory write: the kill switch, the
write cap and the forge audit apply.

## VEX is required for security work

A workflow does security work when it has a scan with a security job or a
crew whose name says security. The security jobs are `sca`, `sast`,
`secrets`, `iac`, `malscan`, `containers`, `image`, `fix`, `vex-apply`,
`scan`, `triage`, `gha-advisories` and `gha-code-scanning`.

- **Publishing**: every `draft_pr` in such a workflow must have a `vex` step
  before it. If not, publishing fails with `vex_required`.
- **Running**: a security run's `draft_pr` checks the newest `vex` step that
  succeeded before it.
  - If none succeeded, the step fails with `vex_required`. The refusal is
    audited.
  - If it recorded a document, the document is committed to the branch as
    `.vulnetix/vex/keleustes-<run>.openvex.json` before the pull request
    opens. That is the directory Belai writes VEX to.
  - If the run had no findings, there is nothing to record and the pull
    request opens without a document.

A `vex` step that runs after a gate records the findings as `fixed`. The
built-in fix workflows record VEX between their quality gate and the
pull request.
