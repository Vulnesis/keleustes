# Checkpoints

Checkpoints (the Checkpoints screen and the Cockpit's "Needs you") list
everything waiting on a person: approvals, gates, pull requests to review,
offline nodes, and questions open sessions are waiting on.

## Questions on the forge

A session's question can be carried by an issue or pull request in the
session's repository. The question's checkpoint then links to it, and a
comment there answers the question, so a person can answer from the forge
(or from anything that posts to it) without opening Keleustes.

### Linking a question

- **The session reports it.** A host sends the URL with the question
  (`PendingAsk.forge_url` in `proto/keleustes/node/v1/node.proto`).
- **By hand, or from another harness:**

  ```sh
  keleustes checkpoint link <ask-id> https://github.com/acme/api/issues/7
  ```

- **As an MCP tool.** `keleustes mcp` is an MCP server on stdin and stdout
  with one tool, `link_checkpoint`, which does the same. Add it to a harness
  on the machine Keleustes runs on.
- **Keleustes opens the issue**, for a session that cannot:

  ```sh
  keleustes checkpoint file <ask-id>
  ```

  To do this for every question, set **Settings > Forge > Open issues for
  waiting questions** (`forge.question_issues`) to `private` for private
  repositories only, or `on` for every managed one. It is off by default,
  because everyone who can read the repository can read the question. An issue
  is opened when a question has waited 2 minutes without a link, at most 10 an
  hour. It starts no workflow, and Keleustes closes it once the session no
  longer waits.

The link is refused, and the refusal recorded in the audit ledger, when:

| Refused when | Why |
|---|---|
| The URL is not an https link to an issue, pull request or merge request | Only issues and pull requests carry questions. |
| The repository is not the session's own | A session cannot point its question at another project. |
| The session is not waiting on that question, or has ended | The link would answer nothing. |
| The session has no repository | There is nothing to check the link against. |

A link made is in the audit ledger too (kind `session`, with its source:
`host`, `cli`, `mcp` or `keleustes`).

### Answering on the forge

A comment on the linked issue or pull request answers the question once:

- Only the repository's owner, members and collaborators answer. Other
  comments are ignored, and the ignored comment is in the audit ledger.
- Comments the factory wrote and `/sf` commands are never answers.
- A comment whose first line is one of the question's options (its id or
  its label, any case, such as `Allow once` or `deny`) picks that option;
  the rest of the comment is the note. Any other comment is the answer's
  text.
- The session receives the answer as "<author> answered on <comment
  link>:" followed by the comment.
- While the factory is paused or stopped, a comment does not answer: the
  refusal is a `factory.refused` event, as for a prompt.
- After the first answer, later comments on that issue do nothing for
  that question. A question answered in Keleustes first is closed the
  same way.

Comments reach Keleustes through the GitHub poller (`github.issue.comment`
events), so an answer lands within one poll.
