# Webhooks

Keleustes polls managed repositories (every 2 minutes by default). With
webhooks on, the forge tells Keleustes when a repository changes, and
Keleustes reads that repository about two seconds later. Polling stays on as
the fallback, at a [slower pace](#polling-with-webhooks).

Webhooks are off until you turn them on, because they open a port.

## Set it up

1. **Make the port reachable.** Keleustes listens on `0.0.0.0:7480`. Forward
   that port from your router to this machine, or put a reverse proxy or
   tunnel in front of it.
2. **Tell Keleustes its public address.** A bare IP works. You own the DNS
   record if you use a name: point an A (or AAAA) record at your public IP.

   ```sh
   keleustes config ingress.public_base http://203.0.113.7:7480
   keleustes config ingress.webhooks on
   ```

3. **Add the webhooks.** `plan` shows what would change on the forge and
   `apply` does it. Name repositories with `--repo`, or use `--all` for every
   managed one:

   ```sh
   keleustes webhooks plan --repo acme/api
   keleustes webhooks apply --repo acme/api
   keleustes webhooks status --repo acme/api
   ```

GitHub sends a ping when a hook is added. `status` shows when the last
delivery arrived, and what GitHub or GitLab reports about the hook.

Only a repository administrator can manage webhooks. If you are not one, send
an administrator the settings and the page to enter them on:

```sh
keleustes webhooks show acme/api --secret
```

`keleustes webhooks ask acme/api` opens an issue on the repository that asks
for the webhook. It leaves out the secret and your address, which you send
privately. When `apply` was refused, Readiness also raises an action with
these steps, or with the `gh` command that adds a missing scope.

If your provider puts you behind carrier-grade NAT, your router has no public
address to forward from. Use a tunnel, or stay with polling.

## Settings

In Settings > Webhooks, or with `keleustes config`:

| Key | Default | Meaning |
|---|---|---|
| `ingress.webhooks` | `off` | Take deliveries. |
| `ingress.listen` | `0.0.0.0:7480` | IP and port to bind. |
| `ingress.public_base` | | Scheme, host and port forges deliver to. No path. |
| `ingress.tls` | `http` | What the listener itself speaks (below). |
| `ingress.cert_file`, `ingress.key_file` | | PEM files for the HTTPS modes. |
| `ingress.events` | `all` | Which events the webhooks ask for (below). |
| `ingress.generation` | `1` | Raise it to change every webhook secret. |

Changes apply without a restart, within 30 seconds. A renewed certificate
file is read at the next start, or when a setting changes.

| `ingress.tls` | Use it when |
|---|---|
| `http` | The forge delivers to a bare IP, or a proxy or tunnel ends TLS for you. Deliveries are signed but not encrypted, so someone on the network path can read them. |
| `insecure_ssl` | You want encryption without a trusted certificate. The forge is told not to check it. Without certificate files, Keleustes makes its own. |
| `cert` | You have a name and a trusted certificate. |

| `ingress.events` | The webhooks ask for |
|---|---|
| `all` | Everything Keleustes reads: pushes, pull requests, reviews, issues, comments, CI, releases, packages, deployments and security alerts. |
| `triggers` | What the triggers of your published workflows need, plus pull requests, issues and comments. |
| `triggers, release` | The same, plus the events you name, by their GitHub names on every forge. Without `triggers`, only the named ones are added. |

With `triggers`, publishing a workflow can change what is needed. Readiness
then says the webhook lacks events; run `apply` again.

GitLab needs an `https` public address. It sends the secret itself in a
header instead of signing the body, so plain HTTP would give the secret away.

## Changing and removing

Run `apply` again after you change the public address, `ingress.tls` or
`ingress.events` or `ingress.generation`. It edits the webhook it added before and never adds a
second one. It also puts back what someone changed on the forge.

| `plan` says | Meaning |
|---|---|
| add | The repository has no webhook of ours. |
| update | Ours differs; the reason follows. A webhook at exactly our address that `apply` did not write counts as ours, and is updated once because its secret cannot be read. |
| in step | Nothing to do. |
| left alone | A webhook has our path at another address. It may be a colleague's Keleustes, or yours before a reinstall. `apply --adopt` takes it over. |
| not possible | The reason follows, such as a missing permission. |

Readiness checks the webhooks `apply` added and raises an action when one
changed or its deliveries fail ([Readiness](readiness.md#rules)). GitLab stops
calling a webhook that keeps failing: fix the address, then send a test from
its webhook page to start it again.

All other webhooks are left alone. `keleustes webhooks remove` deletes ours;
run it before you stop managing a repository or clear the public address.

- The secret goes to the forge through the CLI signed in on this machine,
  never through a node.
- Gitea and Forgejo ignore a new secret when a webhook is edited, so there an
  update deletes the webhook and adds it again. They have no setting per
  webhook to skip the certificate check, so `insecure_ssl` is refused.
- Every change is in the audit ledger, without the secret.

## Address and secret

The address is worked out from the repository, so it is the same after a
restart, a reinstall or a move to another IP:

```
<public_base>/hooks/<forge>/<host>/<owner>/<repo>
http://203.0.113.7:7480/hooks/github/github.com/acme/api
```

The secret is derived (HKDF-SHA256) from one random key sealed in the vault,
the address path and `ingress.generation`. Every repository has its own, and
asking again gives the same one. A vault that is lost or replaced means new
secrets.

## Polling with webhooks

A repository is polled at every fifth interval (10 minutes by default) instead
of every one while all of these hold:

- `apply` wrote its webhook, for your current address and with every event
  (`ingress.events` is `all`).
- A delivery, other than a ping, arrived in the last 24 hours and since
  Keleustes started.
- No board card is linked to its issues. Changes to cards are sent to the
  forge when the repository is polled.

Some things come without a delivery, such as a pull request that now
conflicts, and can take until the next poll to show. Refreshing by hand reads
every repository.

## What a delivery does

A delivery is only a signal to read. Its contents are used to check the
signature and then dropped: what changed is read from the forge, by the same
pass the poller runs. So an event starts a workflow once, whether the webhook
or the poller noticed it first, and a delivery someone recorded and sent
again can cause a read and nothing else.

| Answer | Meaning |
|---|---|
| 202 | Taken. |
| 200 | This delivery was taken before. |
| 401 | The signature is missing or wrong. The answer is the same whether or not the repository exists. |
| 404 | Signed correctly, but the repository is not managed. |
| 413 | Larger than 25 MB. |
| 503 | The factory is paused or stopped. Polling catches up when it runs again. |

The same listener takes replies from Teams and Google Chat, under
`/hooks/chat/` ([Answer from chat](chat.md)). Those are checked the way each
service signs them.

Deliveries are in the audit ledger (`webhook.deliver`) with their event name
and delivery id. Refused callers are counted and recorded at most once a
minute. Starting, stopping or failing to listen is recorded as
`webhook.listen`.
