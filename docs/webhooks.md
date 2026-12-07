# Webhooks

Keleustes polls managed repositories (every 2 minutes by default). With
webhooks on, the forge tells Keleustes when a repository changes, and
Keleustes reads that repository about two seconds later. Polling stays on as
the fallback.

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

3. **Get the repository's webhook settings** and enter them on the forge
   page it names:

   ```sh
   keleustes webhooks show acme/api --secret
   ```

GitHub sends a ping when you save the hook. A 202 answer means it works.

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
| `ingress.generation` | `1` | Raise it to change every webhook secret. |

Changes apply without a restart, within 30 seconds. A renewed certificate
file is read at the next start, or when a setting changes.

| `ingress.tls` | Use it when |
|---|---|
| `http` | The forge delivers to a bare IP, or a proxy or tunnel ends TLS for you. Deliveries are signed but not encrypted, so someone on the network path can read them. |
| `insecure_ssl` | You want encryption without a trusted certificate. The forge is told not to check it. Without certificate files, Keleustes makes its own. |
| `cert` | You have a name and a trusted certificate. |

GitLab needs an `https` public address. It sends the secret itself in a
header instead of signing the body, so plain HTTP would give the secret away.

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

Deliveries are in the audit ledger (`webhook.deliver`) with their event name
and delivery id. Refused callers are counted and recorded at most once a
minute. Starting, stopping or failing to listen is recorded as
`webhook.listen`.
