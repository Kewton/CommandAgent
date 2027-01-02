# Providers

[日本語](../ja/providers.md) | [Guide index](../README.md)

CommandAgent supports separate executor and planner roles. `--provider` and
`--model` configure execution; `--planner-provider` and `--planner-model`
configure planning. If the provider roles match, the planner inherits the
executor model unless it is overridden.

## Choose models by role

Do not infer a role recommendation from parameter count alone. Measure the
executor, planner, and classifier together with the fixed
[role-pair model probe](model-probe.md#role-pair-procedure), then run the
required smoke and full-scenario checks. The classifier has no CLI model flag;
set `classifier_model` and `classifier_provider` in the selected preset.

For the exact local Ollama setup measured on 2026-08-22, the supported starting
combination is `qwen3.8:27b-mlx` for executor and planner plus `qwen3.5:4b` for
the classifier. The 4B classifier completed 4/4 observed classifier tasks in
the relevant arms and took 176–304 ms in the final hybrid. A smaller planner is
not recommended from that evidence: warm 9B was slower than 27B, and 4B met the
planner JSON contract in only 1/2 observations. See the [measured record and
exact model digests](../model-probe-results/2026-08-22-local-role-pairs.md).

This is a digest-, host-, context-, and build-specific probe/smoke starting
point, not a built-in default or a universal quality tier. Re-measure before
adoption when any of those inputs changes.

## Provider matrix

| Provider | CLI value | Required key | Obtain/setup | CommandAgent endpoint | Configuration |
| --- | --- | --- | --- | --- | --- |
| Ollama | `ollama` | none for a local server | [Ollama quickstart](https://docs.ollama.com/quickstart) | `--ollama-host`, default `http://localhost:11434`; `/api/chat` is appended | `--provider ollama --model <model-id>` |
| LM Studio | `lm-studio` | none by default; `LM_STUDIO_API_TOKEN` when server authentication is enabled | [LM Studio local server](https://lmstudio.ai/docs/developer/core/server) | `--lm-studio-host`, default `http://localhost:1234`; OpenAI-compatible `/v1` routes are appended | `--provider lm-studio --model <model-id>` |
| Generic OpenAI-compatible | `openai-compatible` | none by default; the process variable named by `--api-key-env` when authentication is enabled | server or gateway documentation | explicit `--base-url`; an optional trailing `/v1` is normalized | `--provider openai-compatible --base-url <url> --model <model-id>` |
| CommandInfer | `commandinfer` (preset provider; OpenAI-compatible transport) | none by default; the process variable named by `api_key_env` when authentication is enabled | [CommandInfer](https://github.com/Kewton/CommandInfer) | `COMMANDINFER_BASE_URL` or an explicit `base_url`; `/v1/models` negotiation | preset `provider = "commandinfer"` with `base_url` and optional `model` / `context_budget` |
| OpenAI | `openai` | `OPENAI_API_KEY` | [Create an OpenAI API key](https://platform.openai.com/api-keys) | fixed `https://api.openai.com`; explicit `--api chat-completions` (default) or `--api responses` | user credentials store or process environment |
| Gemini | `gemini` | `GEMINI_API_KEY` | [Create a Gemini API key in Google AI Studio](https://aistudio.google.com/app/apikey) | fixed Google Generative Language endpoints | user credentials store, process environment, or deprecated workspace `.env` |
| Anthropic | `anthropic` | `ANTHROPIC_API_KEY` | [Messages API documentation](https://docs.anthropic.com/en/api/messages) | fixed `https://api.anthropic.com`; `/v1/messages` with `anthropic-version: 2023-06-01` | user credentials store or process environment |

CommandAgent does not accept `GOOGLE_API_KEY` as a substitute for
`GEMINI_API_KEY`, even though some Google client libraries do. When planner and
executor use different cloud providers, configure both required keys and set an
explicit planner model.

## Configure credentials

`OPENAI_API_KEY`, `GEMINI_API_KEY`, `ANTHROPIC_API_KEY`, `LM_STUDIO_API_TOKEN`, and
the variable named by `--api-key-env` or preset `api_key_env` resolve in this order: the process
environment, then the user-wide credentials store at
`~/.commandagent/credentials.env`, then (for Gemini only, temporarily) the
workspace `.env` fallback. A process environment value always overrides the
store. CommandAgent never accepts a key value in command arguments or presets.

`LM_STUDIO_API_TOKEN` is optional and read from the same sources. Leave it
unset for the default unauthenticated local server. Set it only when LM
Studio's Require Authentication setting is enabled. The GUI server's LM Studio
model discovery reads the process environment only; a token that exists only in
`~/.commandagent/credentials.env` is not used for that discovery.

The generic provider never accepts a key value in arguments or presets.
`--api-key-env <NAME>` or preset `api_key_env = "NAME"` names an optional
credential variable; omit it for an unauthenticated server.

### User-wide credentials store

The opt-in store is `~/.commandagent/credentials.env`. If the file does not
exist, CommandAgent falls back cleanly to the process environment. Write one
`KEY=VALUE` line per file line (blank lines and `#` comments are ignored;
whitespace is trimmed and one pair of surrounding quotes is stripped). Do not
add the shell-only `export` prefix; values are not expanded as shell
expressions.

On Unix, the store must be a regular file owned by the current user with mode
`0600` inside a real `~/.commandagent` directory owned by the current user with
mode `0700`. CommandAgent refuses a symlink, non-regular file, hard link,
group/world-accessible file (`mode & 0o077 != 0`), or group/world-writable
parent directory, and reports the refusal in `commandagent --doctor`
(`credentials.store`, `✗`). If `~/.commandagent` is a symlink or not a
directory, the store is ignored without reading it, normal runs use only the
process environment, and `--doctor` reports a warning.

Credential values in the store are protected by four layers: the OS read
sandbox denies `.commandagent/credentials.env` (macOS Seatbelt and Linux
Landlock), the tool path guard blocks direct Read/Write/Edit/Glob/Grep/Bash
references, startup secret scrubbing registers every non-empty value including
custom `api_key_env` values so logs, Gate 1 cards, and Acceptance Sheets redact
them, and the permission/owner/symlink checks enforce the store's hygiene.

CommandAgent reads the store once at process start. Restart CommandAgent,
including the REPL and the GUI server, after editing the file. A key added
while the GUI server is running is read by delegated CLI children at their own
start, but the GUI server's projection catalog does not know the new value
until the server restarts. If the store or the combined secret catalog exceeds
its bounds, the CLI refuses to start, the GUI withholds projected content, and
`--doctor` reports a failure.

### Shell environment

Export the key into the shell that launches CommandAgent:

```bash
export OPENAI_API_KEY="<secret>"
# or
export GEMINI_API_KEY="<secret>"

commandagent --provider openai --api responses --model <openai-model-id>
```

Do not run `echo $OPENAI_API_KEY`, `env`, `printenv`, or shell tracing to verify
the value on a shared screen or in captured logs. After startup, use `/status`
to confirm the effective provider and model settings; it does not print the key.

### Workspace `.env` (deprecated fallback)

For Gemini only, the `<workspace>/.env` fallback remains temporarily, where the
workspace is the canonical `--cwd` or current directory:

```dotenv
GEMINI_API_KEY=<secret>
```

This fallback is deprecated; prefer `~/.commandagent/credentials.env` or the
process environment. When a selected executor, planner, or classifier uses
Gemini and its key comes from workspace `.env`, `--doctor` reports the
deprecation in its Gemini key check and the interactive REPL prints a one-time
notice to stderr. It is not emitted as an extra line on non-interactive stdout
or `--summary-json`. Restrict the file to its owner on Unix-like systems:

```bash
chmod 600 .env
```

The repository ignores `.env`, but verify ignore rules in any workspace before
committing. Never commit, paste, record, or show key values on screen. If a key
is exposed, revoke it at the provider and replace it.

## OpenAI model identity

Use an exact GPT-5.6 tier ID: `gpt-5.6-luna`, `gpt-5.6-terra`, or
`gpt-5.6-sol`. The ambiguous alias `gpt-5.6` is rejected because it routes to
Sol rather than preserving the requested tier. Terra also rejects invented
suffixes such as `-latest`; only the exact ID or a provider-published
`gpt-5.6-terra-YYYY-MM-DD` snapshot shape is accepted. Prefer a published
snapshot-qualified ID when repeatable comparisons matter. CommandAgent records
the requested and returned model IDs plus `system_fingerprint` in the provider
turn event so endpoint drift can be audited without exposing credentials.

The `gpt-5.6` alias rejection applies to every role that uses the built-in
OpenAI provider: executor, planner, and classifier. It is a check on the
built-in OpenAI provider only and is not applied to the generic
`openai-compatible` transport, which forwards the model ID unchanged. In the
REPL, `/model <id>` and a `/provider openai` switch run the executor check again
before the new selection is applied.

OpenAI Chat Completions reasoning effort is opt-in. Set
`COMMANDAGENT_OPENAI_REASONING_EFFORT` in the process environment only when an
explicit effort value is required. If it is unset or empty, CommandAgent omits
the control from the request; it does not synthesize a model-specific default.
The same declaration is rendered as `reasoning.effort` for Responses.

API selection is also declaration-only. Omission means Chat Completions;
CommandAgent never infers an API from a model name. Responses native-tool turns
retain the provider's reasoning output items and replay them with subsequent
function outputs in the same run. Response IDs, service tier, cached input
tokens, and reasoning-token counts are recorded in provider turn events.

## Anthropic (Claude)

The built-in `anthropic` provider calls the Messages API at the fixed
`https://api.anthropic.com/v1/messages`. Every request sends the pinned
`anthropic-version: 2023-06-01` header and the API-required `max_tokens`, taken
from `num_predict` (default `8192`). The base URL cannot be changed by an
environment variable or a flag, so a run cannot be redirected to another host.

Native tool use maps assistant calls to `tool_use` blocks and tool results to
`tool_result` blocks. `--tool-protocol text` sends no `tools` field and flattens
both to plain text, because the Messages API rejects those blocks without a
`tools` declaration. An interrupted history whose `tool_use` has no following
`tool_result` is also flattened. System and developer messages are joined into
the top-level `system` prompt.

Anthropic has no built-in default model: when a role resolves to Anthropic
without an explicit model, startup is refused before any request. Pass
`--model <claude-model>`, or set `model` in the preset, for every Anthropic
role. The provider does not combine with `--api responses`; use the default
Chat Completions surface for OpenAI roles instead. `--think` keeps its existing
Ollama-only check. Streaming is not implemented, so a turn uses the single
non-streaming response.

`ANTHROPIC_API_KEY` is read from the process environment and then
`~/.commandagent/credentials.env`; the deprecated workspace `.env` fallback is
not used for Anthropic. `commandagent --doctor` reports whether the key is
present and where it came from, and probes `GET /v1/models` with the key and the
pinned version; with `--offline` it reports the probe as not attempted instead
of sending it. The key is never printed in doctor JSON, error hints, Gate 1
cards, or Acceptance Sheets.

## LM Studio server and models

Start the server from LM Studio's Developer tab or with `lms`, then select an
exact model identifier returned by `/v1/models`:

```bash
lms server start
curl http://localhost:1234/v1/models
commandagent --provider lm-studio --model <model-id> \
  --lm-studio-host http://localhost:1234
```

The host flag accepts either `http://localhost:1234` or
`http://localhost:1234/v1`; CommandAgent normalizes the optional `/v1` suffix.
Chat Completions is the default. Select LM Studio's Responses endpoint with
`--api responses`. Native function tools are enabled by default; use
`--tool-protocol text` when measuring a model that does not reliably produce
structured tool calls.

LM Studio provider turns currently use the non-streaming client path. An
interactive REPL remains functional when `--stream on`, but output is rendered
after each provider turn completes.

## Generic OpenAI-compatible servers

Use the generic provider for vLLM, llama.cpp, an OpenAI-compatible Ollama
endpoint, or a compatible internal gateway. Supply the server root or `/v1`
URL; CommandAgent normalizes the optional `/v1` suffix and appends the selected
Chat Completions or Responses route. Chat Completions remains the default.

```bash
export VLLM_API_KEY="<secret>" # omit for an unauthenticated server
commandagent --provider openai-compatible \
  --base-url http://localhost:8000/v1 \
  --api-key-env VLLM_API_KEY \
  --model <served-model-id>
```

The same settings can be kept in a preset without storing the secret:

```toml
[preset.gateway]
model = "<served-model-id>"
provider = "openai-compatible"
base_url = "https://gateway.example.com/v1"
api_key_env = "GATEWAY_API_KEY"
```

The base URL must use HTTP or HTTPS and cannot contain credentials, a query, or
a fragment. The configured environment-variable name is recorded for
diagnostics, but its value is redacted and never written to events. Native
function tools and the existing validated text/XML fallback are available;
use `--tool-protocol text` when a compatible server or model does not reliably
implement structured tool calls. By default a provider turn stays on the
single non-streaming response. An explicit `stream = "on"` (`--stream on`, a
preset, or the stream key in a config file) instead carries the
`chat_completions` transport as a server-sent event stream, so a slow turn is
not cut off by an idle proxy; an absent or `"off"` value, the `responses` API,
and any run under a `usage_tariff` wallet or a provider-billed wallet
(`run_budget`) stay on the single non-streaming response. Raw chunks are
rendered only for an interactive stdin and stdout TTY. The existing
Escape/Ctrl-C provider cancellation boundary remains active either way.

LM Studio uses this same transport with its existing `lm-studio`,
`--lm-studio-host`, and `LM_STUDIO_API_TOKEN` names. Those settings remain
backward compatible and are not automatically rewritten to the generic form.

The interactive `/provider` command accepts only `ollama`, `lm-studio`,
`openai`, `gemini`, and `anthropic`, so it cannot select this generic provider. Configure it
for a role with `--provider`, `--base-url`, and `--api-key-env`, or a preset,
and restart CommandAgent to change it. Whenever the executor, planner, or
classifier resolves to `openai-compatible`, its base URL is required.

### OpenRouter provider routing

A preset can declare OpenRouter provider routing with `openrouter_provider`, a
one-line inline table that accepts only `only`, `order`, and
`allow_fallbacks`. CommandAgent sends exactly the declared keys as the
top-level `provider` object of each Chat Completions or Responses request, so
no relay is needed. Keep the key itself in the process environment and name
only the variable in the preset:

```toml
[preset.glm_openrouter]
provider = "openai-compatible"
model = "z-ai/glm-5.3-flash"
base_url = "https://openrouter.ai/api/v1"
api_key_env = "OPENROUTER_API_KEY"
api = "chat_completions"
tool_protocol = "native"
openrouter_provider = { only = ["open-inference/fp4"], allow_fallbacks = false }
```

- `only` is the set of allowed providers and `order` is a preference order;
  CommandAgent never rewrites one into the other, and keeps the list order and
  values as written. Each is a non-empty list of at most 32 distinct slugs:
  segments of letters, digits, `-`, `_`, or `.` joined by `/`, at most 128
  bytes each. CommandAgent keeps no list of real providers.
- `allow_fallbacks` is sent only when written; it is never filled in.
- A base slug and a variant slug are different requests: `open-inference`
  allows every OpenInference variant, while `open-inference/fp4` names the fp4
  variant only. `only = ["open-inference"], allow_fallbacks = false` matches a
  relay that adds that same object.
- Routing values are not `${ENV}`-expanded. An unknown key, a wrong type, an
  empty list, a malformed or repeated slug, or a control character is a
  configuration error that names the file, line, and key but never the value.
- Routing is sent only by the executor, planner, or classifier roles that
  resolve to `openai-compatible`; LM Studio, Ollama native, OpenAI, and Gemini
  roles never receive it. A preset that declares routing without any
  `openai-compatible` role fails before any request. The routing is fixed when
  the client is built, and every clone, retry, and native or text tool turn
  sends the same object. A server rejection such as HTTP 400 or 404 stays a
  failure and is never resent without the routing.
- A child preset or a higher-precedence config file replaces the whole table;
  keys are not merged with an inherited table. `openrouter_provider = {}`
  clears an inherited routing and sends no `provider` key.
- Reasoning effort is unchanged and can be combined with routing, for example
  `COMMANDAGENT_COMPATIBLE_REASONING_EFFORT=low`.

### Replaying reasoning through a tool loop

Some compatible models (OpenRouter models such as Qwen and Claude are the
motivating case) return their own thinking on the assistant message. The Chat
Completions client can record that thinking and send it back on the same
assistant message in every later request of the run, so the model can think
across tool calls instead of losing its reasoning each turn.

This is opt-in and **off by default**. Set

```bash
export COMMANDAGENT_COMPATIBLE_REASONING_REPLAY=1
```

`1`, `true`, `on`, and `yes` (case-insensitive) turn it on; anything else,
including unset and empty, leaves it off. With it off nothing is recorded,
attached, or sent, and the request body of LM Studio and every other compatible
server is byte-for-byte what it was before this setting existed.

Scope:

- Only the generic **`openai-compatible`** transport replays reasoning. LM
  Studio, Ollama native, OpenAI, and Gemini roles never do, even with the
  setting on.
- Replay reads `choices[0].message.reasoning_details` when the reply carries
  it, otherwise a `reasoning` or `reasoning_content` string. An array is
  replayed block for block, in the same order and as the exact JSON bytes
  received (key order, whitespace, and escapes survive), and the request holds
  exactly one `messages` array. A bare string is returned under the same member
  name it arrived by. When `reasoning_details` is present it decides: an empty
  array, `null`, or any other shape sends nothing back and does not fall back to
  a string member. Blocks are never edited and never rendered as content.
- It applies to **Chat Completions only**. The Responses path is unaffected.
- The turn's transport follows the rule in
  [Configuration](configuration.md): it stays on the single non-streaming
  response by default and is carried as server-sent events only under an
  explicit `stream = "on"` with no wallet. Replay applies to a streamed reply
  too, read from each chunk's `choices[0].delta`; pieces sent under a repeated
  `index` are joined when every piece is a `reasoning.text` increment whose
  members are only `type`, `text`, `format`, and `index`, whose `text` is a
  string, and whose `type` and `format` do not differ: their `text` is
  concatenated in arrival order into one block (`type`, `text`, `format`,
  `index`) and replayed once. Any other repeated `index` is dropped whole, and
  each dropped piece is counted in `reasoning_replay_dropped_blocks` and
  `reasoning_replay_dropped_types`.

Replay and a **provider-billed run budget (wallet)** can both be on for this
route. Under a wallet the body is no longer re-serialized before it is reserved
and sent: the exact bytes, a replayed block's included, go through
`BudgetedBody::from_bytes`, so the bytes that are reserved, the bytes that are
sent, and the ledger's `body_sha256` are one and the same. The reservation's
`input_bound` counts those bytes, so a replayed block's bytes are inside the
bound. With replay off, or with no wallet, the request body is byte-for-byte
what it was before this option existed. (Before Issue #1124 the two were refused
together with `reason: "compatible_reasoning_replay_with_run_budget"` /
`reason: "exact_json_with_run_budget"`; those refusals are gone.)

Replay and a reasoning effort are independent: a non-`none` value of
`COMMANDAGENT_COMPATIBLE_REASONING_EFFORT` (or a preset's value) is sent
together with the replayed blocks, and `none` keeps working as before.

The thinking is treated as opaque harness state, not as text. It never appears
in the assistant's content, the TUI, tool feedback, an event, or a run trace;
the events record only counts and block types. A block that the existing
free-value secret scrub would change cannot be sent edited, so it is dropped
instead — both when the reply is parsed and again immediately before each send,
so a value registered between the two also drops its block. The reply's
`provider_response` event adds `reasoning_replay_blocks`,
`reasoning_replay_dropped_blocks`, and, when any block was dropped,
`reasoning_replay_dropped_types`; a block dropped only at send time is recorded
on that request's `provider_request` event as
`reasoning_replay_send_dropped_blocks` and `reasoning_replay_send_dropped_types`.
Dropped types are always a known type or the fixed name `unknown` — a type
name a registered value would rewrite is also `unknown` — never a block's own
free-form type string, and no reasoning text is recorded. A block that repeats a
member name is dropped whole on both boundaries. Both count and type fields are
always present on a replaying client's request event, even at zero.

A session saves only the number of blocks an assistant message carried
(`reasoning_unsaved_blocks`), never their text, so a resumed run replays none of
them; re-saving a loaded session keeps that count, and the next request reports
it as `reasoning_replay_unsaved_blocks`. A replay-only client is the one that
puts these on the wire: handing a replay-on history to a client without replay
sends no carry at all. The replayed bytes count toward the compaction budget
as the JSON text that is sent. Compaction keeps an assistant message's reasoning with that message's
tool calls, and drops them only together.

`commandagent --doctor` reports the requested object, its source preset, and
the roles that send it in `config.openrouter_provider_routing`, with
`server_support_verified: false`; the check sends no request. With routing
declared, `provider_request` adds `requested_provider`,
`provider_routing_source`, and `provider_role`, and each successful (2xx)
response body adds an `openrouter_provider_observed` event. Its
`response_provider` is the response's top-level `provider` field exactly as
the upstream reported it (`response_provider_status: "reported"`), or null with
`missing`, `invalid`, or `unparseable`. That field is the upstream's own
statement, not an independent attestation, and it is optional in the
published schema; CommandAgent never fills it in from the requested routing or
from the transport name, and a provider name alone does not prove which
variant (such as fp4) served the request. Without routing, requests and events
are exactly as before.

### On-demand vLLM / CommandInfer

vLLM servers and on-demand orchestration backends such as
[CommandInfer](https://github.com/Kewton/CommandInfer) expose an
OpenAI-compatible endpoint, so one preset can follow the server that the
backend launches. Keep the endpoint, model, and budget in `${ENV}` references
and name the key variable instead of storing its value:

```toml
[preset.vllm_on_demand]
provider = "openai-compatible"
base_url = "${VLLM_BASE_URL}"
model = "${VLLM_SERVED_MODEL}"
context_budget = "${VLLM_CONTEXT_BUDGET}"
api_key_env = "VLLM_API_KEY"
chat_timeout_secs = 300
tool_protocol = "native"
```

```bash
export VLLM_BASE_URL="<vllm-base-url>"
export VLLM_SERVED_MODEL="<served-model-name>"
export VLLM_CONTEXT_BUDGET="<context-budget>"
commandagent --preset vllm_on_demand --doctor
```

Set `VLLM_API_KEY` in the process environment when the server requires
authentication, and omit `api_key_env` for an unauthenticated server: a named
but unset variable makes `--doctor` report a failed key check. The preset
stores the variable name, not the key.

- Match `model` to vLLM's `--served-model-name`, not the raw Hugging Face repo
  ID. A repo ID the server did not publish is absent from `/v1/models`, and
  `--doctor` reports it as absent.
- Set `context_budget` below the server's `--max-model-len` and leave headroom
  for output tokens. CommandAgent's default is `65536`, which can exceed a
  single-GPU `max_model_len`; the preset above sets it explicitly.
- The remote default for `chat_timeout_secs` is `180`. Raise it, for example to
  `300`–`600`, for heavy generation turns. `openai-compatible` resolves as a
  remote provider, so this default applies even to a loopback base URL.
- When a thinking model runs behind a vLLM `--reasoning-parser`, opt in with
  `COMMANDAGENT_COMPATIBLE_REASONING_REPLAY=1` to replay its reasoning across
  the tool loop (Chat Completions only, off by default). Use
  `--tool-protocol text` as a fallback when the server or model does not
  reliably produce structured tool calls.
- Run `commandagent --doctor` before mutating tasks. It calls `/v1/models` and
  reports whether the endpoint is reachable and the configured `model` is
  visible.

#### CommandInfer auto-negotiation

CommandInfer is declared explicitly with `provider = "commandinfer"` in a
preset, or by building an `openai-compatible` base URL from
`COMMANDINFER_BASE_URL`. The URL shape and model name never decide it. A
CommandInfer declaration probes `/v1/models` once per process with a short
timeout:

- When the server reports `max_model_len`, the automatic `context_budget` is
  `min(65536, max_model_len - headroom)` with
  `headroom = clamp(max_model_len / 4, 1024, 8192)`. Without `max_model_len`
  the existing resolution is kept and `--doctor` says it was not reported.
  The budget uses the smallest `max_model_len` among the executor and planner
  CommandInfer models; the classifier model is excluded.
- An explicit `context_budget` (flag or preset) above `max_model_len` is
  refused with an error; a value between `max_model_len - headroom` and
  `max_model_len` is kept unchanged and `--doctor` warns that the output margin
  is below the recommended headroom. `context_budget` is one run-wide value: a
  clamp negotiated for a CommandInfer role also applies to roles on other
  providers, and `--doctor` reports it as `run-wide context_budget`.
- A loopback CommandInfer provider defaults `chat_timeout_secs` to `600`;
  an explicit value wins. Remote hosts keep the remote default.
- `--init-config`, `--init`, and `--doctor` detect CommandInfer from
  `COMMANDINFER_BASE_URL` and report the negotiated model and safe
  `context_budget` without printing the URL or credentials. `--init` and
  `--init-config` write a `provider = "commandinfer"` preset with
  `base_url = "${COMMANDINFER_BASE_URL}"`, never the URL value, and never
  overwrite an existing config. `--offline` never probes a non-loopback host,
  and invalid or credential-bearing URLs are refused without echoing them.
- A probe failure (connection refused, timeout, non-2xx, unparsable JSON, or a
  warming-up server) never fails the run: it warns once with the host kind only
  and keeps the configured model and context budget. `--doctor` reports the
  host kind (`loopback` or `remote`), never the URL.
- Only a role whose whole inheritance chain ends at the built-in default model
  may follow the automatic first served model from the probe. A model chosen by
  the preset or a CLI flag, and any role that inherits it (for example a planner
  or classifier inheriting the preset `model`), is never replaced by the first
  served model.
- In the REPL, `/model <id>` also updates the planner and the classifier when
  they inherit their model from their parent, including roles whose model was
  automatically negotiated; a role pinned by a preset or flag keeps its own
  model.
- Existing `openai-compatible` presets using `${VLLM_BASE_URL}` and
  `${VLLM_CONTEXT_BUDGET}` keep working unchanged.

```toml
[preset.commandinfer]
provider = "commandinfer"
base_url = "${COMMANDINFER_BASE_URL}"
api_key_env = "VLLM_API_KEY"
```

The `/v1/models` probe sends no credentials, so a server that requires
authentication (401/403) is never negotiated; `api_key_env` applies only to later
chat requests. No probe is sent, and no warning is printed, when all three hold:

- the variable named by `api_key_env` has a non-blank value (process environment
  or credentials store);
- no role on this connection takes the first model the probe would report (each
  model is set by a preset or flag, or inherited from one that is);
- `context_budget` is configured (flag or preset).

`--doctor` then reports CommandInfer negotiation as `probe skipped` (pass, with
`details.probe_skipped: true` in JSON). Models and budget resolve as they do
after a refused probe. Without the probe, a `context_budget` above the server's
`max_model_len` is not refused at start; this also applies to a server that
needs no authentication when a key is configured and all three hold.

The written `base_url = "${COMMANDINFER_BASE_URL}"` is a
reference, not a stored URL: a later start still needs `COMMANDINFER_BASE_URL`
in the environment, and without it config resolution stops because
`COMMANDINFER_BASE_URL` is not set.

#### Cold-start wait for on-demand backends

On-demand backends such as CommandInfer may return `503 Service Unavailable`
(or `502`/`504`, or refuse the connection while starting) until the vLLM worker
and model finish loading. Set `cold_start_timeout_secs` in the preset to opt in
(a positive integer in seconds; there is no CLI flag):

```toml
[preset.commandinfer]
provider = "commandinfer"
base_url = "${COMMANDINFER_BASE_URL}"
cold_start_timeout_secs = 120
```

- Cold-start waiting is off by default for ordinary `openai-compatible`
  presets and auto-enabled with a 120-second ceiling for a declared
  CommandInfer configuration. The default `--chat-retries` value is unchanged;
  `--chat-retries 0` disables cold-start waiting as well (there is no separate
  cold-start budget).
- While waiting, HTTP `503`/`502`/`504` responses and, only in cold-start mode,
  connection-refused errors are retried with bounded backoff, honoring a
  numeric `Retry-After` header on `503`/`502`/`504`. Every wait is bounded by
  the ceiling, the remaining provider-call/step time, and cancellation.
- HTTP `429` keeps today's `--chat-retries` handling, and other retryable
  statuses keep their existing behavior. Ollama, OpenAI, Gemini, Anthropic, and
  LM Studio without the preset key keep today's retry behavior exactly.
- Permanent client errors such as `400`, `401`, and `404` fail immediately, are
  never retried, and record a typed event with an actionable error message.
- `SIGINT` and REPL Escape/cancellation interrupt a cold-start wait promptly.
- Waiting is visible in the TUI footer/activity text and in `events.jsonl` via
  `provider_cold_start_wait`, `provider_cold_start_exhausted`, and
  `provider_cold_start_permanent_failure`. These events carry only `status`,
  `waited_secs`, `attempt`, and `ceiling_secs`, never URLs or credentials.
- When the startup `/v1/models` probe failed while the server was warming and a
  role's whole inheritance chain stayed at the built-in default model, the first
  model-using request resolves the first writable reported model inside the
  same cold-start ceiling before anything is displayed: in headless runs after
  the run guard and preflight and before dispatch, and in the REPL at the start
  of each request that uses a model (before routing and the Gate 1 card). The
  card, progress lines, result and `--summary-json` then show the model that is
  actually sent. A chosen model (preset, flag, `/model`, or a role inheriting
  it) triggers no such re-read. `--run-plan` and `--run-ultra-plan` read and
  check the saved plan first: a file that cannot be used is reported at once,
  and a step plan that has only `report` steps (with no `expected_paths` or
  `verify`) runs without waiting. While waiting, the REPL shows that it is waiting
  for the CommandInfer server's model list and that Ctrl-C stops the wait; when
  the wait is used up, it returns to the prompt and shows the next step (start
  the server, or choose a model with `/model`). The re-read corrects only the
  model ID; its `max_model_len` is not used to change `context_budget`. A
  `/provider` that moves only the executor leaves a pinned planner with no chosen
  model in this state: it still resolves the served model and shows it (its model
  source becomes `default:planner`).

## Ollama host and models

Ollama requires a running HTTP server and a locally available model. Local API
access at the default address does not require an API key. CommandAgent passes
the resolved `context_budget` as Ollama `options.num_ctx`, passes `num_predict`,
keeps a model loaded for 10 minutes, and appends API routes to the configured
host. `commandagent --doctor` displays both the context budget and the matching
Ollama `num_ctx` value. After the first provider turn loads the model, `ollama
ps` reports that value in its `CONTEXT` column.

### Ollama thinking

Use `--think` to send Ollama's top-level `think` request field for every role
whose resolved provider is Ollama. A bare flag sends boolean `true`; explicit
values use the unambiguous equals form:

```bash
commandagent --provider ollama --model qwen3 --think
commandagent --provider ollama --model gpt-oss:20b --think=high
commandagent --provider ollama --model qwen3 --think=false
```

Accepted values are `true`, `false`, `low`, `medium`, and `high`. Models such as
GPT-OSS require a level rather than a boolean. CommandAgent does not infer model
support: Ollama remains responsible for accepting or rejecting the value. When
neither the executor nor planner uses Ollama, `--think` is an error.

Ollama returns thinking-capable output separately in `message.thinking`.
CommandAgent intentionally excludes that text from the TUI, assistant content,
conversation history, and events; only the final `message.content` and tool
calls continue through the existing response path. See Ollama's official
[thinking documentation](https://docs.ollama.com/capabilities/thinking) for
model-specific behavior.

### Local setup

```bash
ollama serve
ollama pull <model-id>
curl http://localhost:11434/api/tags
commandagent --provider ollama --model <model-id>
```

`/api/tags` should list the exact model ID, including any tag. See the official
[Ollama API introduction](https://docs.ollama.com/api/introduction) and
[list-models endpoint](https://docs.ollama.com/api/tags).

### Remote or non-default host

Set the server's bind address in the Ollama process, then tell CommandAgent the
reachable base URL:

```bash
OLLAMA_HOST=0.0.0.0:11434 ollama serve
commandagent --ollama-host http://server.example:11434 \
  --provider ollama --model <model-id>
```

`OLLAMA_HOST` configures the Ollama server; CommandAgent itself reads
`--ollama-host`. Do not include `/api` in the flag value because CommandAgent
adds `/api/chat` and `/api/tags`. Exposing Ollama beyond localhost has network
security consequences; follow the official
[Ollama server configuration](https://docs.ollama.com/faq) and restrict access.

## Secret-handling checklist

- Store cloud keys and tokens in `~/.commandagent/credentials.env` (mode `600`,
  directory `700`) or only in the launching process environment. Gemini may
  temporarily also use workspace `.env`. Never put a cloud key in
  `config.toml`, a preset, a suite, a goal, or a command argument.
- Store an LM Studio token only in the same credential sources when server
  authentication is enabled; it is unnecessary for the default server.
- Enforce owner-only permissions (`600`) on the credentials store and any
  temporary workspace `.env` where Unix permissions are available, and avoid
  symlinks for the store.
- Restart CommandAgent, including the REPL and GUI server, after editing
  `~/.commandagent/credentials.env`.
- Do not display a key value on screen, include it in screenshots, paste it into
  issues, or capture it in terminal transcripts.
- Keep credential files out of version control and review staged files before
  committing.
- Use separate, least-privilege keys where the provider supports them, and
  rotate a key immediately after suspected exposure.
- Treat the Ollama host as a service endpoint. Do not expose an unauthenticated
  local server to an untrusted network.
- Apply the same restriction to LM Studio, especially when Serve on Local
  Network is enabled.
- When you must use a workspace `.env` value, give it a credential-like name so it is masked by
  fragment, not only where it appears whole.
- A registered credential value is masked in full and by any contiguous 16-character fragment (in a
  URL, its userinfo, query, and a random key segment); ordinary values — `host:port`, paths, model
  names — are masked only as a whole value, and values under 8 characters are not registered, so do
  not rely on redaction for short secrets.
- The command-text check inspects the text it is given and is not a sandbox; run with
  `--sandbox required` for OS-level isolation.
