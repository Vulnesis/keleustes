# Local model broker: shared-file changes

From the local model work (docs/local-llm.md). Every change below is
additive. The numbers come after the harness A2A and native-session work
(#46), so none of them collide with it.

## node.proto

| Message | Field | Number |
| --- | --- | --- |
| `JoinRequest` | `string kind` (`node` or `broker`) | 5 |
| `Hello` | `string kind` | 3 |
| `NodeFrame.body` | `BrokerStatus broker_status` | 16 |
| `Capabilities` | `BrokerCaps broker` | 15 |
| `Dispatch` | `string title` | 61 |

New messages: `BrokerStatus`, `Gpu`, `ModelServer`, `ModelDownload`,
`LocalModel`, `BrokerCaps`, `LogBatch`, `LogLine`, `LogAck`, `RelayUp`,
`RelayDown`, `LlmRequest`, `LlmChunk`.

New services:

- `Broker` (broker certificates only): `Logs(stream LogBatch) returns
  (LogAck)` and `Relay(stream RelayUp) returns (stream RelayDown)`.
- `Llm` (node certificates only): `Complete(LlmRequest) returns (stream
  LlmChunk)`.

`go_package` in both proto files now names `github.com/vulnesis/belai`, the
module's current path, and `just proto-go` passes the same module.

## Store

Migration `0273_llm_broker.sql` in both dialects:

- `nodes.kind` and `join_tokens.kind`, default `node`;
- `llm_providers`, `llm_model_cards`, `llm_launch_profiles`;
- `broker_status`, `broker_metrics`, `broker_log_lines`, `llm_usage`.

## Workspace dependencies

New in `[workspace.dependencies]` for `kls-broker` (and `regex` for
`kls-core`): `axum`, `hmac`, `rustls`, `tokio-rustls`, `hyper-util`, `tower`,
`http`, `http-body-util`, `libc`, `regex`. New crates: `kls-broker` (binary,
Unix only) and `kls-llm-presets` (library shared by the broker, core and UI).

## belai

The belai side lands in its own PR:

- regenerate `internal/factorylink/nodev1`;
- provider kind `keleustes-broker`, whose base URL may be
  `keleustes-relay://<id>/v1`, served by a `factorylink` relay transport over
  `Llm.Complete`;
- `X-Vulnetix-Nonce-Mode` on requests to a `keleustes-broker` provider;
- `Dispatch.title` names an rc session and becomes a harness thread name when
  it fits `ThreadNameShape`; hosts advertise `title` in `dispatch_features`.

Until it lands, a belai host ignores `Dispatch.title` and does not recognise
the provider document's kind, so a dispatched local provider is refused when
it is installed. Everything on the Keleustes side works without it.
