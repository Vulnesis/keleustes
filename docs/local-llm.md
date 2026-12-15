# Local models

Keleustes runs OpenAI-compatible model servers on machines you own and offers
them to belai hosts and to Keleustes itself (session naming). The piece that
runs on the model machine is `kls-broker`, a headless Unix binary that joins
Keleustes as a node of kind `broker`.

The broker is thin. It keeps no database and makes no policy decision:
Keleustes decides, and the broker checks shapes and runs fixed argv. It
downloads models, starts and supervises one server per provider, puts an
OpenAI proxy with client keys and the Belai nonce protocol in front of it,
and streams every log line back to Keleustes.

## Supported servers

| Runtime | Preset id | Notes |
| --- | --- | --- |
| llama.cpp `llama-server` | `llama-server` | GGUF. Vulkan, CUDA, ROCm, Metal or CPU, as built. |
| vLLM on CUDA | `vllm-cuda` | AWQ, GPTQ, FP8 or BF16 weights. |
| vLLM on ROCm | `vllm-rocm` | As above. On a GPU ROCm does not list, the profile sets `HSA_OVERRIDE_GFX_VERSION` and is labelled experimental. |
| vLLM CPU backend | `vllm-cpu` | BF16. Slow at long context; for testing. Reserves `gpu_memory_utilization` of all RAM (0.5 in the built-in profiles); a container gets a 4 GiB `/dev/shm`. Checked with vLLM 0.29 in the CPU release image under podman. A container that downloads its own model mounts the broker's Hugging Face cache (`<data>/cache/huggingface`), so a restart does not fetch it again; `HF_TOKEN` is passed by name only. A stopped server's container is removed by name, and so is a leftover one before each start. |
| ollama | `ollama` | Pulls through ollama's own API. |
| LiteLLM proxy | `litellm` | |
| LM Studio | `lmstudio` | `lms server start`. |
| Custom | `custom` | Any OpenAI-compatible server. Every field is unlocked and the Load dialog shows one line: "Custom providers: some features may not work." |

Each preset lists the features it supports (streaming, usage, tools, vision,
embeddings, prefix caching and so on). The Load dialog shows them as tags under the
launch settings.

## Model cards and launch profiles

A model card describes one model: context length, architecture, licence,
whether it is gated, and the artifacts available (GGUF quants with size and
SHA-256, AWQ, BF16). The broker fetches cards from Hugging Face (the token goes
only to `huggingface.co`, with no redirects) and caches them for a day.
Keleustes keeps a copy so the screens work while the broker is offline. The
README text is display only. It never reaches a model or the audit ledger.

A launch profile is a saved way to serve a card: runtime, artifact, the
preset's fields, environment, an optional sandbox, and whether it is the
preferred profile. A provider points at one profile. Switching profiles stops
the server and starts the other one under the same served model name, so belai
profiles and grants stay valid.

Built-in profiles (`kls-broker profiles`):

| Profile | Runtime | Preferred |
| --- | --- | --- |
| `gemma-4-e4b-llama-vulkan-q4km` | llama-server, Q4_K_M, 128K context | yes |
| `gemma-4-e4b-vllm-rocm-awq` | vLLM ROCm, AWQ | no |
| `gemma-4-e4b-vllm-rocm-bf16` | vLLM ROCm, BF16 | no |
| `gemma-4-e4b-vllm-cpu-bf16` | vLLM CPU, BF16 | no |
| `gemma-4-e2b-*` | the same four for Gemma 4 E2B | llama-server |

Built-in profiles are read only in the app. Save a copy to change one, or put
a file in its place.

### Profiles as files

Your profiles are files in the library folder ([The library as
files](library.md)): `launch-profiles/<id>.yaml`, one profile each.

```yaml
name: Gemma E2B, short context
card: google/gemma-4-E2B-it
runtime: llama-server
model: {type: hf, repo: unsloth/gemma-4-E2B-it-GGUF, quant: Q4_K_M}
served_model_name: gemma-4-e2b
values:
  ctx_size: 32768
  n_gpu_layers: 99
```

- The id is the file's name. A file with a built-in's id is used in its place;
  deleting it puts the built-in back. The built-in ones are
  `library/launch-profiles/` in the repository, copied to
  `builtin/launch-profiles/`. They follow each release.
- A file is the whole profile, checked as it is in the app. An unknown field is
  refused, and the last working version stays in use.
- A file cannot use the `custom` runtime, which runs any program, or hold
  anything that looks like a secret. Profiles that do stay in the app only.
- A profile a provider uses cannot be deleted or change its
  `served_model_name`.

When a file changes how a running server starts, the server is restarted with
it within a few seconds of its broker being online. A change to the name,
labels, card or `preferred` restarts nothing.

### When a profile does not start

Keleustes remembers, for each provider, the last profile that got its server
ready. If a changed or newly chosen one crashes, is refused by the broker, or is
not ready after 30 minutes, that last one is started again. Local models says
which profile failed and why. The failed one is not tried again until it
changes, you pick it, or you press **Try again**.

With no earlier profile to go back to, the broker keeps retrying as before. If
the kill switch is on, nothing is sent, and the server takes the change at its
next start.

## Sandbox

When the broker finds a working `bwrap`, a profile may set `sandbox: bwrap`
and the server runs inside bubblewrap: its own PID, IPC and user namespaces,
`/usr` and `/etc/ssl` read only, the model directory read only, a writable
cache and tmp directory, and only the GPU device nodes it needs (`/dev/dri`,
plus `/dev/kfd` for ROCm). Credential directories in the home directory
(`~/.ssh`, `~/.aws`, `~/.config/gh` and others) are hidden, and credential
files such as `~/.netrc` read as empty. The network is shared so the server can
bind its port. A profile that asks for the sandbox on a broker without `bwrap`
refuses to start; it never runs unsandboxed instead. The screens show a
"sandbox" tag on the profile and on the running server.

Every server, sandboxed or not, gets a scrubbed environment: provider keys,
cloud credentials, forge tokens, the SSH and GPG agents and the session bus are
removed. `HF_TOKEN` is added only for a gated download.

## The Local models screen

System > Local models opens on what is in memory. The sidebar row counts the
models loaded now, and clicking it always returns here.

**Machines.** One card per broker: its GPU memory and RAM as bars split into
what loaded models hold, everything else, and free, from the broker's own
measurements (below). An offline machine says that Keleustes cannot unload
anything there until its broker is back, and whether it had models loaded
when it was last heard from; **Copy start command** gives
`kls-broker service start`, or **Start broker** when it is this machine.
**Machine details** opens its panel, and **Add machine** mints a broker join
token.

**Loaded now.** Every server an online broker reports, with its state
(serving, ready, idle for how long, loading with its progress), runtime,
context, speed, requests in flight, the name clients call and the proxy
address, and how much memory it holds and where. Each has:

- **Unload**: `server_stop`. The broker turns new requests away at once,
  gives those in flight or queued up to 30 seconds to finish, then stops the
  server and waits until its processes are gone. Its provider turns off, so
  it stays unloaded until someone loads it again. A server whose provider was
  removed or moved can be unloaded the same way.
- **Unload when idle**: after 15 min, 30 min, 2 h, 8 h or never (below).
- **···**: logs, copy the address, restart (`server_restart`), offer to Belai
  hosts, switch launch settings (when several serve the same name), rotate
  the client key.

**Unload all** asks first, then unloads every model on every online machine.

**On disk, not loaded.** Saved models that are off (providers), then files on
a broker's disk that no saved model uses. Each row has its size and whether
it fits that machine now, fits once something is unloaded, or would spill
into RAM. **Load** opens the Load dialog. A file no launch settings use yet
has **Set up** instead, which opens Find a new model on its repository.
**Delete file** removes the snapshot from disk; **Forget these settings**
removes a saved model that is off. Downloads in progress are listed here too.

### Load a model

One dialog, from **Load a model** at the top or **Load** on a row: the model
(a saved one, or launch settings no saved model uses, which makes a new one),
the machine, the launch settings, when it unloads by itself, and the name
clients call. Who can reach it and Belai dispatch are under "Who can reach
it".

The fit check takes the file's size on that machine plus a sixth for context
and the runtime, against free GPU memory (RAM on a machine without a GPU).
When it fits only once other models are unloaded, the dialog ticks exactly
those, largest first, and the button reads **Swap and load**: each is
unloaded and Keleustes waits until its broker reports the server gone before
it starts the new one (`llm.provider.swapped`). Nothing is loaded when an
unload fails. A file that is not on the machine yet downloads when the model
loads, so its fit is not known.

### Unload when idle

Each saved model may carry an idle limit (the `llm.idle_unload` setting,
provider id to minutes). The broker reports how long each server has been
without a request in flight or queued (`idle_ms`, counted from its start or
its last request); when a status frame shows a ready server past its limit,
Keleustes turns the provider off exactly as Unload does
(`llm.provider.idle_unloaded`). Models loaded from the Load dialog or Find a
new model get 30 minutes unless another is picked; saved models from before
have none until one is set. The limit works while Keleustes runs, since it
reads the brokers' status frames.

### What a model holds

Each server in a status frame carries `mem_bytes`, the resident memory of its
process and every process below it (a sandbox, an engine's workers), and
`vram_bytes`, the GPU memory those processes hold according to
`nvidia-smi --query-compute-apps` (refreshed every 30 seconds). Both are 0
when unknown: on a GPU other than NVIDIA, on a machine other than Linux, and
for a server in a container. A model with neither shows "—".

### The Machine panel

What the broker is in one sentence, then its state, version and when it was
last heard from, the models loaded, GPUs, memory, runtimes, disk and node id.
Under "If something is wrong", each action says what it costs:

| Action | Offered when | What happens |
| --- | --- | --- |
| **Start broker** | it is this machine and its service is stopped | `kls-broker service start`; models stay unloaded |
| **Restart broker** | it is this machine and its service runs | `kls-broker service stop`, then start; models load again |
| **Unload all** | it is online with models loaded | `server_stop` for each, as Unload |
| **Stop and unload** | it is online, or its service runs here | `broker_stop`: every server ends, then the broker |
| **Unlink** | always | revokes the node, as Fleet's Revoke does |

For a machine elsewhere that is offline, the panel gives the command to run
there. **Broker logs** shows its log stream.

## Find a model

**Find a new model** on Local models walks three steps: Find a model, Variant
and server, and Launch settings. The steps are pills under the page title,
with the way back to Local models beside them.

**Find a model.** Type a few words (`coding`, `gemma`) or paste a Hugging Face
repo id, and pick a task (chat, coding, reasoning, vision, embeddings, small
and fast). Keleustes asks Hugging Face's public model API directly
(`crates/kls-core/src/llm/search.rs`): no token is sent, redirects are
refused, a request times out after 10 s and a reply over 8 MiB is dropped.
Every string it returns is cleaned and capped and is shown only; none of it
reaches a model, the audit ledger or a log. Results are folded so that
quantized re-uploads (`base_model:quantized:<repo>`) count toward the model
they come from, and only models a local runtime can serve are listed (text
generation, vision chat, any-to-any and embeddings; speech, image generation
and the rest are left out). Two results with the same readable name are told
apart: a base model reads "base" and someone else's upload names its maker.

Each card says whether the model fits the selected broker's machine, from the
GPU and RAM the broker reported:

| Verdict | Rule |
| --- | --- |
| fits easily | Q4 weights (parameters x 0.62 bytes) plus 1.5 GiB fit in 85% of free GPU memory. On a GPU that shares system memory (its total is at least half the RAM), weights over 10 GB read "tight fit, slow" instead. |
| tight fit, slow | The weights plus overhead fit in 70% of RAM, so part runs on the CPU. |
| needs a bigger machine | Neither. |
| size unknown | The broker reported no memory figures, or the model has no parameter count. |

"Fits this machine" (on by default) keeps only "fits easily" and "tight fit"
results. The context memory
estimate shown on the Launch step is about 4.5 GiB per 128K tokens per 8B
parameters.

**Variant and server.** Pick a GGUF build (most downloaded first; AWQ builds
for vLLM are listed beside them), then a quant. The quant list shows file
sizes read from the build's own file list (`?blobs=true`), with split files
joined and projector files left out, and a fit verdict per size. Q4_K_M is
picked first. The common quants are listed; "Show all" lists every one.
Then pick the server: llama-server is recommended for GGUF; vLLM needs the
original or an AWQ build. "Download" fetches the model card through the
broker and asks for the download with the broker's name typed to confirm, as
in Download by repository.

**Launch settings.** The served name, context (with its memory estimate), GPU
or CPU, parallel requests, the sandbox (offered only when the broker found a
working bubblewrap) and reach. "Will it fit" adds the weights and the context
memory against the GPU's free memory. The command the broker will run is the
launch profile's own plan, the same argv `kls-broker` builds. "Unload when
idle" sets its idle limit (30 minutes unless changed). "Save profile" stores
the launch profile; "Save and start" also creates the provider, mints its
client key (shown once), starts the server and returns to Local models, where
it shows under Loaded now.

**Download by repository**, under Find a model, fetches a card and downloads
a file from an exact Hugging Face repository without searching (see Model
library below).

### Your own advice

The figures and texts above are defaults: `library/model-advice/` in the
repository, copied to `builtin/model-advice/` in the library folder
([The library as files](library.md)). To change some, put only those values
in `model-advice/<name>.yaml`:

```yaml
fit:
  gpu_share: 0.75          # leave more GPU memory free
tasks:
  coding:
    words: [code, coder, devstral]
quants:
  "Q8*": { note: our default on the big machine }
contexts:
  65536: whole repositories
  262144: null             # no longer offered
default_quant: Q5_K_M
```

- Maps merge by key, `null` removes an entry, and a list or a single value
  replaces the default. Values you leave out follow later releases; a full
  copy of the builtin file does not.
- `quants` keys are sizes, with `*` at either end for anything. An exact
  name counts first, then the longest pattern.
- A `recommend` text can hold `{size}`, and `recommend.gpu` also `{backend}`.
- The screen uses a saved file at once. A file with an unknown field or a
  figure out of range is refused, and its last working version stays in use.

How results are found, folded and ranked is not configurable.

## Set up a broker

On the machine Keleustes runs on, the broker is set up when the window opens
([install.md](install.md#the-model-broker)). For another machine, **Fleet → Add
node → Remote host** gives one command that installs, joins and starts it, with
belai or alone. Step by step:

1. On the model machine:

   ```sh
   curl -fsSL https://raw.githubusercontent.com/Vulnesis/keleustes/main/install.sh | sh -s -- --broker --install-dir ~/.local/bin
   ```

2. In Keleustes open **Local models** and choose **Add broker**, or run
   `keleustes token new --broker`. The token lasts 30 minutes.
3. On the model machine, pass the token on stdin, never as an argument:

   ```sh
   kls-broker join             # paste the token, then Ctrl-D
   kls-broker service install  # run it as your service on 127.0.0.1:18090
   ```

   `kls-broker run` serves in the foreground instead. `kls-broker status`
   shows the version, the join and the service; `kls-broker service
   uninstall` stops and removes the service.

Two shortcuts skip the copying:

- **This machine.** The Add broker panel offers **Install on this machine**,
  and **Fleet → Add node → This host** does the same with a choice of address.
  Keleustes downloads `kls-broker` if it is missing, runs `kls-broker join` with
  a token it makes itself on stdin, then `kls-broker service install`.
- **A belai host.** On a host joined with `--keleustes-manage=provision`, the
  host's Products list has **Model broker** → **Install**. The host downloads
  the `kls-broker` asset of the version you pin (this server's by default),
  checks it against the release's `checksums.txt`, joins with a single-use
  broker token Keleustes mints when the action is sent (in the action's grant,
  written to `kls-broker join` on stdin, never argv), and installs the service.
  Upgrade and uninstall are there too.

The service is a systemd user unit (`~/.config/systemd/user/kls-broker.service`)
on Linux, which stops at logout unless `loginctl enable-linger` is set, and a
launchd agent (`~/Library/LaunchAgents/is.vulnes.kls-broker.plist`) on macOS. No
step needs root. A Homebrew install's unit names `opt/keleustes/bin/kls-broker`,
which survives `brew upgrade`, and installing the service again restarts it.

One data directory holds one enrollment. `kls-broker join` refuses a token from
a different Keleustes when the directory is already joined, because the first
enrollment would otherwise stop working. Rejoining the same Keleustes needs no
flag; use another `--data` directory for a second broker on one machine, or
`--replace` to move this one.

The Add broker panel (from **Add machine**) follows the steps (token issued,
joined, linked, GPU found, ready) from the broker's own reports.

### Freeing memory and stopping a broker

| Where | Control | What happens |
| --- | --- | --- |
| Loaded now | **Unload** on a model | `server_stop`: requests in flight get up to 30 s, then that server ends |
| Loaded now, Machine panel | **Unload all** | `server_stop` for every server; the broker stays linked |
| Loaded now | **Unload when idle** | the same `server_stop`, sent by Keleustes once the model has idled past its limit |
| Machine panel | **Stop and unload** | `broker_stop`: every server ends, then the broker process |
| Machine panel, for the broker on this machine | **Start broker**, **Restart broker** | `kls-broker service start`, or stop then start |

`server_stop` takes an optional `drain_s` (default 30, at most 120; 0 skips
the wait): while it waits, the proxy answers new requests for that model with
503 "the model is being unloaded".

A stop is done only when the server's processes are gone: TERM, a grace period,
then KILL for the whole process group; a container is stopped and removed, and
LM Studio is told to unload the model. A server that is still there after 150
seconds is reported as a failure and stays listed. What was stopped stays off:
its provider turns off and the broker forgets the server, so a restart or a
login does not load it again.

A person may use these while the kill switch is on, because they only turn
things off. A plan or a workflow may not, and starting is still refused.

A broker that Keleustes revokes stops its servers, forgets them and exits, also
when it was revoked while offline and learns it on its next dial. A broker on
this machine that is not linked here is shown as **This machine** and can be
stopped.

`systemctl --user stop kls-broker`, `kls-broker service stop` and Ctrl-C also
end the servers, but the broker loads the same models when it next starts. Use
`kls-broker service stop --forget` to prevent that. A service installed by an
older version keeps its shorter stop timeout until `kls-broker service install`
is run again.

`kls-broker service install` run again keeps the address the service listens on;
pass `--listen` to change it. Brokers update as described in
[updates.md](updates.md#model-brokers).

On the command line: `keleustes llm free <broker>` and
`keleustes llm stop-broker <broker>`.

A broker certificate can call `Node.Link`, `Host.*`, `Sessions.Audit` and
`Broker.*` only. A belai host's certificate cannot call `Broker.*`. Brokers
take no dispatch and are not listed in New session.

## Providers

On Local models a provider is a saved model. Loading one that does not exist
yet (the Load dialog with launch settings no saved model uses, or "Save and
start" in Find a new model) creates it: a profile, a broker, an id (the name
clients call) and how hosts reach it. On first save Keleustes creates a client
key, shows it once, and stores it in the vault as provider `local-<id>` with
environment name `KLS_LOCAL_<ID>_KEY`. The broker receives only the key's
SHA-256. **Rotate key** replaces it the same way.

| Action | What happens |
| --- | --- |
| Load | `server_start` host action with the profile and key hashes |
| Unload | `server_stop` |
| Launch settings (menu) | `profile_switch` (same served name) |
| belai dispatch on | the provider document is saved in the library and installed on every belai host that takes `library_install`; dispatches naming `local-<id>` carry its key in the grant |
| belai dispatch off | dispatches stop carrying the key; relayed calls are refused |
| Forget these settings | only for a provider that is off |

Every action goes through the host action path: kill switch, A2A, policy and
audit. The same operations are on the command line:

```sh
keleustes llm brokers
keleustes llm add gemma --broker <node-id> --profile gemma-4-e2b-llama-vulkan-q4km
keleustes llm enable gemma
keleustes llm dispatch gemma on
keleustes llm switch gemma gemma-4-e2b-vllm-cpu-bf16
keleustes llm rotate-key gemma
```

## Model library

Local models lists the snapshots on every broker's disk that nothing runs
from under **On disk, not loaded**, with **Delete file**. **Download by
repository** (under Find a model) pulls new ones:

1. Pick a broker, type a Hugging Face repository and **Fetch card**. The card
   is kept, so it is listed under **Kept cards** and opens while the broker is
   offline.
2. Pick an artifact (format and quant, with its size) and **Preview
   download**. The broker answers with the files, the bytes and the
   destination, and checks free disk again when the download starts.
3. Type the broker's name and **Download**. Progress shows on the broker's
   card; the files are checked against the card's sizes and SHA-256.

A launch profile with a Hugging Face source runs from the pulled copy once it
is on disk, so the server starts offline. **Remove** deletes a snapshot after a
second click; the broker refuses while a running server uses it, and the
screen offers no Remove for a model a provider is running from.

The same steps on the command line (a broker by name or node id):

```sh
keleustes llm card gpu-box unsloth/gemma-4-E2B-it-GGUF
keleustes llm cards
keleustes llm pull gpu-box unsloth/gemma-4-E2B-it-GGUF --quant Q4_K_M            # preview
keleustes llm pull gpu-box unsloth/gemma-4-E2B-it-GGUF --quant Q4_K_M --confirm gpu-box
keleustes llm models
keleustes llm rm gpu-box unsloth/gemma-4-E2B-it-GGUF@<revision>                    # preview
keleustes llm rm gpu-box unsloth/gemma-4-E2B-it-GGUF@<revision> --yes
```

`pull` waits for the download (`--wait 0` returns once it is queued). Like
every host action these need the running app or `keleustes --headless` to
deliver them to the broker.

## How belai reaches a model

The provider document installed on a host has kind `keleustes-broker` and
API `openai-chat`. Its base URL is one of:

- the broker's own address plus `/v1` (`reach: direct`), when hosts can reach
  it;
- `keleustes-relay://<id>/v1` (`reach: relay`), when they cannot. belai sends the
  request over its existing mTLS link with `Llm.Complete`; Keleustes checks
  the kill switch and that the provider is offered, drops any `authorization`
  header the host sent, adds the client key from the vault, and forwards the
  request down the broker's `Broker.Relay` stream.

Only allow-listed paths (`/v1/chat/completions`, `/v1/completions`,
`/v1/embeddings`, `/v1/responses`, `/v1/models`, `/v1/nonces`) and headers (`content-type`,
`accept`, `traceparent`, `x-belai-session-id`, `x-vulnetix-nonce-mode`) cross
the relay. A grant never carries a base URL.

## Nonce protocol

The proxy serves `GET /v1/nonces` (HMAC-signed nonces, 24 hour expiry, modes
`observe`, `enforce` and `canonical`) and reads `X-Vulnetix-Nonce-Mode` on each
request: observe reports, enforce strips blocks with an unknown or failing
nonce, canonical strips them and rewrites the rest in canonical form. The
`X-Vulnetix-Firewall-Nonce` response header reports the counts. Tampered
blocks are an audit fact (`broker.nonce_tampered`).

## Logs, metrics and audit

The broker sends its own log and every server's stdout and stderr with
`Broker.Logs`, numbered per source, and spills to disk while offline. Keleustes
scrubs each line (tokens, bearer values, `hf_` and `sk-` keys), stores it for
`llm.log_retention_days` (default 14), and runs a closed table of patterns over
it:

- out of memory, GPU errors, unsupported model, load failures and a busy port
  become audit facts;
- vLLM throughput and KV cache lines and llama.cpp eval speed and context size
  become metrics, kept `llm.metrics_retention_days` (default 30).

Raw lines never enter the audit ledger. Per-request usage rides on the same
stream and is added to the usage table under source `broker` at zero cost. The
**Local models** screen has a log tail with a source filter and search.

## Session titles

With a provider set in `llm.naming.provider` (or `llm.default_provider`) and
`llm.naming.enabled` not `false`, a dispatched session with a prompt and no
title gets one from the model: at most 64 printable ASCII characters, no
leading dash, 4 second limit. Any failure uses the first line of the prompt.
The title travels in `Dispatch.title` to hosts that advertise `title`; belai
uses it as the session name and passes it to a harness that takes a name flag.

```sh
keleustes llm title "fix the login redirect after the OAuth callback"
```

## Running a profile without Keleustes

For a quick check on the model machine:

```sh
kls-broker probe
kls-broker pull unsloth/gemma-4-E2B-it-GGUF --format gguf --quant Q4_K_M
KLS_BROKER_KEY=test kls-broker serve --seed gemma-4-e2b-llama-vulkan-q4km
curl -s -H 'authorization: Bearer test' localhost:18090/v1/models
```

`kls-broker plan --seed <id>` prints the argv a profile would run. `serve`
prints server lines to stderr as `[source] text`.

## Settings

| Key | Default | Meaning |
| --- | --- | --- |
| `llm.default_provider` | unset | provider Keleustes uses for its own calls |
| `llm.naming.enabled` | `true` | draw session titles from a model |
| `llm.naming.provider` | unset | provider for titles (falls back to the default) |
| `llm.log_retention_days` | 14 | broker log lines |
| `llm.metrics_retention_days` | 30 | broker metrics and per-request usage |

A gated model needs a vault provider `huggingface` with environment name
`HF_TOKEN`. It is granted to a broker only for `card_fetch`, `model_pull`,
`server_start`, `server_restart` and `profile_switch`.
