# Answer questions from Slack

When a session stops to ask something, Keleustes can post the question to a
Slack channel. A reply in its thread answers it. If the question is linked to
an issue or pull request ([Checkpoints](checkpoints.md)), the thread shows the
link and the reply is copied there.

Keleustes opens the connection to Slack (Socket Mode), so this needs no public
address. It is off until you turn it on.

## Set it up

1. Create a Slack app at <https://api.slack.com/apps>.
   - Turn on **Socket Mode** and create an app token (`xapp-`) with
     `connections:write`.
   - Add the bot scopes `chat:write` and `channels:history` (for a private
     channel, `groups:history`).
   - Under **Event Subscriptions**, subscribe the bot to `message.channels`
     (for a private channel, `message.groups`).
   - Install the app, copy its bot token (`xoxb-`), and invite the app to the
     channel.
2. In **Vault > Connectors**, add Slack with both tokens.
3. Set the channel and who may answer, in **Settings > Chat replies** or with:

   ```sh
   keleustes config chat.channel C012AB3CD
   keleustes config chat.people "U012AB3CD=Ana, U045EF6GH=Bo"
   keleustes config chat.replies on
   ```

A member id is in the person's Slack profile, under **Copy member ID**.

## Who may answer

Only the people in `chat.people`. Their replies act with your rights: they can
allow what a session asks permission for, and the copy on the issue is posted
by your forge account. Anyone else in the channel is ignored, and that is
recorded. An empty list means nobody.

Everyone in the channel can read the questions, which may name files and
commands. Choose the channel with that in mind.

## What a reply does

| When | The reply |
|---|---|
| The question is open | Answers it. A first line that matches an option picks it; anything else is the answer's text. It is also copied to the linked issue. |
| It was answered already, and is linked to an issue | Becomes a comment there, which can start follow-up work like any comment ([Remediation workflows](remediation.md)). |
| It was answered already, with no link | Is not used, and the thread says so. |

- The copy is quoted under the person's name, so a `/sf` command in chat is
  not run.
- Only new messages of up to 4,000 characters count. Edits are ignored.
- While the factory is paused or stopped, nothing is posted and replies are
  not taken. Send them again afterwards.
- Questions asked while Keleustes was not connected are not posted later.
  They are still in Keleustes.
- The audit ledger records each question posted and each reply (`chat`), with
  who sent it and without the text.

This is separate from the one-way notifications in **Settings >
Notifications**, which post events to a webhook address.
