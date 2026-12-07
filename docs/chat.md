# Answer from chat

Keleustes can post to Slack, Discord, Microsoft Teams or Google Chat when a
session asks something or a workflow run needs someone. A reply there answers
the question. The thread also shows the issue or pull request it is about, and
replies are copied to it.

It is off until you turn it on, and uses one service at a time.

| Service | How replies arrive | Needs |
|---|---|---|
| Slack | Keleustes connects to Slack | Nothing public |
| Discord | Keleustes connects to Discord | Nothing public |
| Teams | Teams calls Keleustes | The [webhook listener](webhooks.md) on an https address |
| Google Chat | Google calls Keleustes | The [webhook listener](webhooks.md) on an https address |

## Set it up

Set up the service as below, then turn chat on in **Settings > Chat replies**
or with:

```sh
keleustes config chat.app slack          # slack, discord, teams, google_chat
keleustes config chat.channel C012AB3CD
keleustes config chat.people "U012AB3CD=Ana, U045EF6GH=Bo"
keleustes config chat.replies on
```

### Slack

1. Create an app at <https://api.slack.com/apps>.
2. Turn on **Socket Mode** and create an app token (`xapp-`) with
   `connections:write`.
3. Add the bot scopes `chat:write` and `channels:history` (for a private
   channel, `groups:history`).
4. Under **Event Subscriptions**, subscribe the bot to `message.channels` (for
   a private channel, `message.groups`).
5. Install the app, copy its bot token (`xoxb-`), and invite the app to the
   channel.
6. In **Vault > Connectors**, add Slack with both tokens.

`chat.channel` is the channel's id. A person's id is in their profile, under
**Copy member ID**.

### Discord

1. Create an application at <https://discord.com/developers/applications>.
2. Under **Bot**, turn on the **Message Content** intent and copy the token.
3. Invite the bot to your server with these permissions: View Channel, Send
   Messages, Create Public Threads, Send Messages in Threads, Read Message
   History.
4. In **Vault > Connectors**, add Discord with the bot token.

With **Developer Mode** on in Discord's settings, right-click the channel or a
person and choose **Copy ID**.

### Microsoft Teams

1. In the channel, add the workflow that posts to the channel when a webhook
   request is received, and copy its address.
2. In the team's settings, under **Apps**, create an **outgoing webhook**. Its
   callback URL is your public address followed by `/hooks/chat/teams`. Copy
   the security token it shows.
3. In **Vault > Connectors**, add Microsoft Teams with both, and give it a
   name.

`chat.channel` is that name, not a Teams id.

Every message starts with a code, such as `[K7M2QX]`. To answer, mention the
outgoing webhook, then write the code and your answer:
`@Keleustes K7M2QX Allow once`.

### Google Chat

1. In the space's settings, under **Apps & integrations**, add a webhook and
   copy its address.
2. In the Google Cloud console, enable the Google Chat API and configure an
   app with an **HTTP endpoint URL**: your public address followed by
   `/hooks/chat/google_chat`. Set the authentication audience to that URL.
3. Add the app to the space.
4. In **Vault > Connectors**, add Google Chat with the webhook's address, and
   give it a name.

`chat.channel` is that name. Mention the app in the thread to answer; Google
sends it only messages that do. People's ids look like `users/123456789`.

### Finding a person's id

If a service does not show ids, let the person reply once. The audit ledger
records the ignored reply with the id, as in `teams:29:1a2b3c`.

## What is posted

| Topic | When | Default |
|---|---|---|
| `question` | A session asks something | Posted |
| `approval` | A run waits for approval | Posted |
| `failed` | A run failed | Posted |
| `notify` | A workflow's notify step | Posted |
| `finished` | A run finished otherwise | Only in a thread the run already has |

`chat.routes` sends a topic to another channel, or turns it off:

```sh
keleustes config chat.routes "failed=C045EF6GH, notify=off"
```

A run has one thread, with everything about it. `failed`, `notify` and
`finished` are not posted during the quiet hours in **Settings >
Notifications**. Approvals are given in Keleustes, not in chat.

## Who may answer

Only the people in `chat.people`. Their replies act with your rights: they can
allow what a session asks permission for, and the copy on the issue is posted
by your forge account. Anyone else in the channel is ignored, and that is
recorded. An empty list means nobody.

Everyone in the channel can read the messages, which may name files and
commands. Choose the channel with that in mind.

## What a reply does

| When | The reply |
|---|---|
| The question is open | Answers it. A first line that matches an option picks it; anything else is the answer's text. It is also copied to the linked issue. |
| It was answered already, or the thread is a run's | Becomes a comment on the issue or pull request, which can start follow-up work like any comment ([Remediation workflows](remediation.md)). |
| There is no issue or pull request | Is not used, and the thread says so. |

- The copy is quoted under the person's name, so a `/sf` command in chat is
  not run.
- Only new messages of up to 4,000 characters count. Edits are ignored.
- While the factory is paused or stopped, nothing is posted and replies are
  not taken. Send them again afterwards.
- What happened while Keleustes was not running is not posted later. It is
  still in Keleustes.
- The audit ledger records each thread and each reply (`chat`), with who sent
  it and without the text.

This is separate from the one-way notifications in **Settings >
Notifications**, which post events to a webhook address.
