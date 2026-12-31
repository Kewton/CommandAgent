# Configuration

[日本語](../ja/configuration.md) | [Guide index](../README.md)

CommandAgent resolves configuration after it canonicalizes the active workspace
from `--cwd` or the process current directory. It reads files but does not
create a config file or populate presets automatically.

## Resolution precedence

For fields that support every layer, the order is:

```text
CLI flag > selected preset field > top-level config key > built-in default
```

Resolution is field-by-field, and not every setting supports all four layers.

| Fields | Implemented order |
| --- | --- |
| `prompt_layout`, `plan_preset` | CLI > preset > top-level key > computed/built-in default |
| `lang` | CLI `--lang` > top-level key > `LC_ALL`/`LC_MESSAGES`/`LANG` (`ja*` -> `ja`, otherwise `en`) |
| `narration` | `--quiet` > preset > top-level key > `normal` |
| `footer` | `--no-footer` or `--footer` > preset > top-level key > `on` |
| `stream` | `--stream` > preset > top-level key > on for REPL, off for direct actions |
| `model`, `provider`, `context_budget`, `chat_timeout_secs`, `num_predict`, `stream_idle_timeout_secs`, `stream_total_timeout_secs` | CLI > preset > built-in/provider-dependent default |
| `cold_start_timeout_secs` | preset only; off by default, auto-enabled at `120` for declared CommandInfer; disabled by `--chat-retries 0` |
| `step_wall_clock_cap_secs` | `--step-wall-clock-cap-secs` > `COMMANDAGENT_STEP_WALL_CLOCK_CAP_MS` > preset > `900` seconds |
| `bash_timeout_secs` | `--bash-timeout-secs` > `COMMANDAGENT_BASH_TIMEOUT_SECS` > preset > `180` seconds |
| `base_url`, `api_key_env` | CLI > preset; used only by `openai-compatible`, whose base URL is required |
| `ollama_host` | `--ollama-host` > preset > `http://localhost:11434`; used only by `ollama` roles |
| `api` | `--api` > preset > `chat_completions` (OpenAI and LM Studio) |
| `tool_protocol` | CLI > preset > provider capability default |
| `planner_model`, `planner_provider` | CLI > preset > executor role inheritance; a different provider requires a planner model |
| `planner_think` | explicit `--think` > preset > `false`; the CLI flag also remains the executor override |
| `classifier_model`, `classifier_provider` | preset > planner role inheritance; a different provider requires a classifier model |
| `profile` | CLI > preset > goal/workspace inference > `generic` |
| `pack` | CLI `--pack` > selected preset; contradictory explicit values fail |
| `extension_root` | CLI `--extension-root` > top-level key > repository-only search |
| `default_preset` | `--no-preset` > `--preset` > first top-level `default_preset` across the config search paths > none |
| `think`, `lm_studio_host`, `max_iterations`, `chat_retries`, `style`, `state_dir`, and other CLI-only fields | CLI value or CLI-declared/built-in default; config files do not accept them |

The timeout default is `600` seconds if any executor, planner, or classifier
role uses Ollama or LM Studio and `180` seconds when all roles are remote.
`context_budget` defaults to `65536`. `num_predict` defaults to `8192`; a preset
may raise it for a thinking model whose reasoning and tool-call arguments share
one output budget.
`plan_preset` is normally `none`; explicit `data` plus `fix` or `investigate`
can compute `profile` before the planner-model default is applied.

`context_budget` measures the provider's reported input tokens for the next turn
(its prompt-token count), not only the characters of the visible history. When a
provider reports a count at or above `context_budget`, the minimal loop compacts
before the next request: it first clears stale reasoning whole, and only removes
older call-and-output runs when the projected count is still at or above the
budget, down to a low watermark that is the larger of 75% of the budget and the
midpoint between the fixed overhead (tool schemas plus the system prompt) and
the budget. Under the token condition it never removes the head system prompt, the
latest user message, or the most recent call-and-output run. Protected evidence is
the same set the character rule protects: for the newest entries, a `Read` tool
output, an `Edit` output whose text mentions an error or a recoverable anchor, and
a `Bash` output that reports a failure, timeout, cancellation, or error. The token
condition removes protected evidence only when removing it can bring the
projected count below `context_budget`; otherwise the evidence stays and the
overage is reported as `over_budget`. The previous character rule
(`context_budget * 4` over the visible text) stays as a second trigger, so a
provider that reports nothing or under-reports is never compacted later than
before; on a character overage the loop may still remove protected history as
before, and an overage it cannot remove prints the same warning as before. When
the fixed overhead alone reaches the budget the loop keeps its previous
behavior. A reply whose prompt-token count is absent or zero
drops the anchor, so the next turn falls back to the estimate instead of firing
on a stale count. Every compaction that the token trigger runs records one
`compaction_applied` event with `trigger_basis` (`actual_usage`,
`fallback_estimate`, or `character_budget`) and host-measured numbers;
`compaction_over_budget` keeps its meaning and keys.

## Configuration search paths

The active workspace is the canonical `--cwd` path, or the canonical process
current directory when `--cwd` is absent. TOML-style files are inspected in
this order, highest priority first:

1. `<workspace>/.commandagent/config.toml`
2. `<workspace>/.anvil/config.toml`
3. `$HOME/.commandagent/config.toml`
4. `$HOME/.anvil/config.toml`

For a top-level key, the first file containing that key wins. For a selected
preset, the first value for each field wins while missing fields can be filled
from later files. This permits a workspace preset to override only part of a
user preset, subject to the [completeness trap](#the-preset-completeness-trap).

The `.anvil/` config names remain supported as legacy reads. New runs, plans,
repairs, and evidence use the matching `.commandagent/` subdirectories; run
inventory, resume discovery, and evidence consumers retain their applicable
`.anvil/` reads. Default session and workspace-history writes use the platform
`commandagent` state directory and fall back to `anvilminimal` when loading or
copying forward existing state.

## Presets

Select a preset with `--preset <name>`, or rely on a top-level `default_preset`
when `--preset` is omitted. A preset section accepts all 30 current keys below.
String/enumeration values must be double-quoted; numeric values are unquoted
integers.

| Preset key | Accepted value | Effective fallback when absent everywhere |
| --- | --- | --- |
| `extends` | one parent preset name | no parent |
| `pack` | exact `"id@MAJOR.MINOR.PATCH"` selector | no pack |
| `model` | model ID string | `qwen3.6:27b-coding-nvfp4` |
| `provider` | `"ollama"`, `"lm-studio"`, `"openai"`, `"openai-compatible"`, `"gemini"`, or `"anthropic"` | `"ollama"` |
| `base_url` | HTTP(S) URL without credentials, query, or fragment | required for `openai-compatible` |
| `ollama_host` | HTTP(S) URL without credentials, query, or fragment; ignored when no role uses `ollama` | `http://localhost:11434` |
| `api_key_env` | process-environment variable name | no bearer authentication |
| `api` | `"chat_completions"` or `"responses"` | `"chat_completions"` |
| `tool_protocol` | `"native"` or `"text"` | provider capability default |
| `planner_model` | model ID string | executor model when providers match; otherwise required |
| `planner_provider` | `"ollama"`, `"lm-studio"`, `"openai"`, `"openai-compatible"`, `"gemini"`, or `"anthropic"` | executor provider |
| `planner_think` | `"true"`, `"false"`, `"low"`, `"medium"`, or `"high"` | `"false"` |
| `classifier_model` | model ID string | planner model when providers match; otherwise required |
| `classifier_provider` | `"ollama"`, `"lm-studio"`, `"openai"`, `"openai-compatible"`, `"gemini"`, or `"anthropic"` | planner provider |
| `context_budget` | non-negative platform-sized integer | `65536` |
| `chat_timeout_secs` | non-negative 64-bit integer | provider-dependent `600` or `180` |
| `cold_start_timeout_secs` | positive 64-bit integer; bounded cold-start wait ceiling in seconds for on-demand `openai-compatible` / CommandInfer endpoints; no CLI flag; `--chat-retries 0` disables cold-start waiting | unset: off, except declared CommandInfer which uses `120` |
| `step_wall_clock_cap_secs` | non-negative 64-bit integer, applied per structured stage | `900` (15 minutes); a run without structured stages keeps one cap for the whole step |
| `bash_timeout_secs` | positive 64-bit integer; the time limit in seconds of one Bash command of the model; zero, a negative, or a non-integer is a configuration error | `180` |
| `num_predict` | positive integer (`${ENV}` expansion allowed); zero, a negative, or a non-integer is a configuration error | `8192` |
| `profile` | profile string | inferred, then `"generic"` |
| `narration` | `"normal"` or `"quiet"` | `"normal"` |
| `footer` | `"on"` or `"off"` | `"on"` |
| `stream` | `"on"` or `"off"` | on for REPL, off otherwise |
| `stream_idle_timeout_secs` | positive 64-bit integer; a streamed turn aborts when no SSE chunk arrives within this many seconds | unset: only the total cap applies |
| `stream_total_timeout_secs` | positive 64-bit integer; the total wall-clock cap of a streamed turn | unset: `chat_timeout_secs` is the total |
| `prompt_layout` | `"stable"` or `"legacy"` | top-level value, then `"legacy"` |
| `plan_preset` | `"none"` or `"profile"` | top-level/computed planner value |
| `openrouter_provider` | one-line inline table with only `only`, `order` (provider slug arrays), and `allow_fallbacks` (boolean), sent as the `provider` object by `openai-compatible` roles; for example with `api = "chat_completions"`, `{ only = ["open-inference/fp4"], allow_fallbacks = false }`; `{}` clears an inherited table (see [Providers](providers.md)) | no routing |
| `classifier_disable_thinking` | `true` or `false`; when `true`, the generic `openai-compatible` Classifier role adds `"chat_template_kwargs": {"enable_thinking": false}` to its Chat Completions body and sends no `reasoning_effort`, so a thinking model can answer within the 64-token classifier cap; requires at least one `openai-compatible` role and is never sent to `Executor`/`Planner`, LM Studio, OpenAI, Ollama, Gemini, or the Responses API | `false` |
| `compatible_reasoning_replay` | `true` or `false`; when `true`, generic `openai-compatible` roles replay the provider's own reasoning blocks on every later request (non-streaming and `stream = "on"` SSE); requires at least one `openai-compatible` role; a non-empty `COMMANDAGENT_COMPATIBLE_REASONING_REPLAY` wins over it | `false` |
| `verify_commands` | one quoted command or an array of quoted commands (repeatable declaration); passing shows only that the given command(s) passed on the final tree and does not vouch for how strong the command is; in this release a passing declaration ends at `reduced` (or `static`), never `full` | no declaration |

`extends` performs single inheritance. The child wins for every field it
defines, while missing fields come from the parent. Parents may themselves
extend one parent; missing parents and cycles such as `a -> b -> a` are errors.
Inherited field diagnostics retain `preset:<parent>` as their source.

Quoted values may contain one or more `${ENV_NAME}` references. CommandAgent
expands them from the process environment before validating the field. This
works for string/enumeration fields and for quoted numeric fields, for example
`context_budget = "${COMMANDAGENT_CONTEXT_BUDGET}"`. An unset, non-Unicode, or
invalid variable reference fails configuration resolution and appears as `✗`
in `--doctor`; the variable's value is never printed.

```toml
[preset.team_base]
provider = "openai-compatible"
base_url = "${TEAM_LLM_URL}"
model = "${TEAM_EXECUTOR_MODEL}"
planner_model = "${TEAM_PLANNER_MODEL}"

[preset.alice]
extends = "team_base"
model = "${ALICE_EXECUTOR_MODEL}"
```

The following complete preset shows the current measured local role split. It
is an explicit example, not a built-in default; read the [role-pair evidence
and scope](../model-probe-results/2026-08-22-local-role-pairs.md) before use.

```toml
[preset.local_role_split]
model = "qwen3.8:27b-mlx"
provider = "ollama"
api = "chat_completions"
tool_protocol = "native"
planner_model = "qwen3.8:27b-mlx"
planner_provider = "ollama"
planner_think = "false"
classifier_model = "qwen3.5:4b"
classifier_provider = "ollama"
context_budget = 65536
chat_timeout_secs = 600
profile = "generic"
narration = "normal"
footer = "on"
stream = "on"
prompt_layout = "legacy"
plan_preset = "none"
```

This exact local probe supports the smaller classifier only. It does not
support replacing the planner with the measured 9B or 4B candidates. Re-run
the [model probe](model-probe.md#role-pair-procedure) and scenario admission
checks when a model digest, host, context, provider, or build changes.

An unknown key or invalid value in a parsed preset is an error naming the file,
line, and `preset.<name>.<key>`. Selecting a name that does not occur in any
search path is also an error; CommandAgent does not silently use defaults for a
missing named preset.

### Missing built-in default model

When neither `--model` nor a preset `model` is set, CommandAgent uses the
built-in default model ID. If the Ollama server does not have that model,
startup provider errors and `--doctor` report that the built-in default was
used and tell you to run `ollama list`, pass an installed model with
`commandagent --provider ollama --model "<id>"`, or set `model` in a
`.commandagent/config.toml` preset. CommandAgent does not pull a model or pick
one for you. An explicit `--model` or preset `model` keeps its existing
`ollama pull <model>` guidance.

### The preset completeness trap

Preset merging stops early once these 11 fields are present: `model`,
`provider`, `planner_model`, `planner_provider`, `context_budget`,
`chat_timeout_secs`, `plan_preset`, `profile`, `narration`, `footer`, and
`stream`.

`prompt_layout`, `api`, `tool_protocol`, `pack`, `planner_think`,
`classifier_model`, `classifier_provider`, `base_url`, `ollama_host`, `api_key_env`,
`openrouter_provider`, `classifier_disable_thinking`, `compatible_reasoning_replay`,
`num_predict`, and `extends` are
accepted but are **not** part
of that completeness test. If a
higher-priority preset already has the 11 completeness fields but omits
`prompt_layout`, CommandAgent stops searching and does not inherit that preset's
`prompt_layout` from a lower-priority file. Put `prompt_layout` in the same
higher-priority preset, or omit enough completeness fields for the intended
lower layer to be visited. Do not assume the 30 accepted keys are the same as
the 11-key early-stop condition.

### Disabling thinking for the classifier

`classifier_disable_thinking` is a per-preset opt-in that is **off by default**.
When `true`, only the generic `openai-compatible` provider's `ProviderRole::Classifier`
Chat Completions request (both the `--model-probe` Task 12 path and the REPL
`ambiguity.rs` route) gains the top-level `"chat_template_kwargs": {"enable_thinking": false}`,
records `classifier_thinking_disabled: true` on `provider_request`, and sends no
`reasoning_effort`, so a thinking model answers within the existing 64-token
classifier cap. `Executor`/`Planner`, LM Studio, OpenAI, Ollama, Gemini, and the
Responses API are unaffected, and with the setting off the request body and
events are byte-identical to before. A turn whose send the run wallet refuses does
not carry `classifier_thinking_disabled`, though it still emits
`provider_request`.

`chat_template_kwargs` is a vLLM/Qwen-style extension, and it is a top-level field
the target server may not know. Some endpoints reached through `openai-compatible`
(the commercial OpenAI API, for example) reject unknown top-level fields with
HTTP 400, so the default is off. Against a server that accepts the field the
request succeeds normally (HTTP 200); only when the connected endpoint rejects
it with HTTP 400 does that single Classifier POST fail, recorded as an ordinary
non-retryable provider error, and CommandAgent does not resend without the field.
When a classifier reply is empty and cut off by the output limit, the route
classifier asks once more with a larger limit (up to 20 s); that retry can add
one request's cost on any provider. Re-asking stays available while each re-ask
returns a usable non-empty answer; an empty re-ask stops re-asking for the rest
of the REPL session, and a timeout during a re-ask stops it only after the
second timeout in the session. For thinking-type route models, set
`classifier_disable_thinking = true` in the selected preset only when the
route/classifier role uses the generic `openai-compatible` provider on Chat
Completions; otherwise choose a non-thinking model for the route/classifier role.

### Replaying compatible reasoning

`compatible_reasoning_replay` is a per-preset opt-in for the same switch the
`COMMANDAGENT_COMPATIBLE_REASONING_REPLAY` process environment variable provides
(Issue #1103), so a thinking model's recommended settings can live entirely in
`[preset.*]`. When `true`, generic `openai-compatible` (`api = "chat_completions"`)
roles record the provider's own reasoning blocks and send them back unchanged on
every later request, in both non-streaming and `stream = "on"` SSE modes; it
requires at least one `openai-compatible` role and is a configuration error
otherwise. The default is `false`.

Precedence is fixed: `COMMANDAGENT_COMPATIBLE_REASONING_REPLAY` wins whenever it
is set to anything but the exact empty string, including a false value (`0`,
`false`, `off`, `no`) and whitespace-only or non-UTF-8 bytes, which parse as off;
when that variable is unset or exactly empty the preset declaration decides; when
neither exists the setting is off. An unknown environment value is therefore off,
not an error. An invalid **preset** value (a quoted string, a number, or any
other non-boolean TOML shape) is a configuration error and never echoes the
value. With the setting off, the request body and events stay byte-identical to
before, and `--doctor` and `/status` report whether it actually applies, its
source (`env`, `preset:<name>`, or `default`), and the reason it does not apply
when an explicit request cannot take effect (no `openai-compatible` role, or the
Responses API), without ever printing reasoning text.

## Top-level keys

Only thirteen keys are valid at the top level of a `config.toml` file:

| Key | Accepted value | Matching CLI override |
| --- | --- | --- |
| `extension_root` | directory path string | `--extension-root` |
| `default_preset` | preset name string | `--preset`, `--no-preset` |
| `narration` | `"normal"` or `"quiet"` | `--quiet` forces `quiet` |
| `footer` | `"on"` or `"off"` | `--footer`, `--no-footer` |
| `stream` | `"on"` or `"off"` | `--stream` |
| `prompt_layout` | `"stable"` or `"legacy"` | `--prompt-layout` |
| `plan_preset` | `"none"` or `"profile"` | `--plan-preset` |
| `lang` | `"en"` or `"ja"`; selects the language for CLI Gate 1 confirmation cards (default `en`; `ja*` locales select `ja`) | `--lang` |
| `request_pattern` | `"off"` or `"jev"`; jev classifies a direct `--prompt` request to add request guidance | `--request-pattern` |
| `request_pattern_threshold` | number from `0` to `1` (default `0.8`); a lower jev confidence adds no guidance | none |
| `request_pattern_endpoint` | `http` or `https` URL without userinfo (default `https://api.typesafe.ai/v1/systemone`) | none |
| `request_pattern_model` | printable ASCII without whitespace, at most 64 characters (default `jev-latest`) | none |
| `request_pattern_timeout_secs` | integer from `1` to `60` (default `3`) | none |

The first top-level `default_preset = "<name>"` found across the configuration
search paths selects `[preset.<name>]` when `--preset` is omitted; workspace
files win over `$HOME` files. An explicit `--preset` overrides it, and
`--no-preset` disables `default_preset` completely for that invocation (it is a
Clap-level conflict with `--preset`). A `default_preset` naming a preset that
does not exist fails at startup and reports `✗` in `--doctor`; it never falls
back to the built-in defaults. When a CLI override against an active
`default_preset` hits a role or preset-pack conflict, the error hints at
`--no-preset`. The value is a literal preset name only: `${ENV}` references are
not expanded, a value containing `$` is rejected without echoing the value, and
an empty or whitespace-only value is an error instead of falling through to
`$HOME`.

An explicit `stream = "on"` (from `--stream on`, a preset, or this key) also
carries the `openai-compatible` provider's `chat_completions` transport as a
server-sent event stream, so a slow turn is not cut off by an idle proxy. The
raw chunks are still rendered only for an interactive stdin and stdout TTY. An
absent or `"off"` value, LM Studio, the `responses` API, and any run under a
`usage_tariff` wallet or a provider-billed wallet (`run_budget`) all stay on the
single non-streaming response. See
[CLI reference](cli-reference.md) for the `--stream` flag.

### Running System One locally

The three `request_pattern_endpoint`, `request_pattern_model`, and
`request_pattern_timeout_secs` keys point `--request-pattern jev` at a local or
custom `/v1/systemone` server instead of the hosted TypeSafe API, with the
defaults `https://api.typesafe.ai/v1/systemone`, `jev-latest`, and `3` seconds
unchanged when unset. For example, `kev.serve --run jaredpalmer/kev-4b --port
8009` and:

```toml
request_pattern = "jev"
request_pattern_endpoint = "http://127.0.0.1:8009/v1/systemone"
request_pattern_model = "kev-4b"
request_pattern_timeout_secs = 5
```

The send side accepts a repo-style model id such as `jaredpalmer/kev-4b`, while
the recorded response `model` stays a short identifier-only value. The server
answers to `kev-latest`, `jev-latest`, or `kev-4b`, so prefer one of those
aliases for `request_pattern_model`.

Authentication is keyed to the endpoint. `JEV_API_KEY` is sent as
`Authorization: Bearer` **only** to the default hosted endpoint
(`api.typesafe.ai`), which stays fail-closed: with no key set, nothing is sent
and the run falls back to `DEFAULT`. When `request_pattern_endpoint` names any
other endpoint, the request carries **no** `Authorization` header even if
`JEV_API_KEY` is set, so a rewritten `config.toml` cannot forward the key
elsewhere. A local keyless server therefore needs no dummy `JEV_API_KEY`. An
invalid value fails startup with the file, line, and key name only; the value is
never echoed.

A calibrated local System One model may report lower `confidence` than the
hosted one. `Kev-4B` is temperature-calibrated and often answers a correct
choice at `0.46`–`0.70`, below the default `request_pattern_threshold` of `0.8`,
so the guidance is dropped. For such a model, lower the threshold to roughly
`0.45`–`0.55`:

```toml
request_pattern_threshold = 0.5
```

The default stays `0.8`; set it to match the model you run.

```toml
extension_root = "extensions"
narration = "quiet"
footer = "off"
stream = "on"
prompt_layout = "stable"
plan_preset = "none"
```

Keys such as `model` are valid inside a preset but invalid at top level.

> **Compatibility change.** Every existing `config.toml` among the four layers
> (`<workspace>/.commandagent`, `<workspace>/.anvil`, `~/.commandagent`,
> `~/.anvil`) is now parsed at startup, with or without `--preset` or CLI
> overrides. An unknown top-level key, invalid TOML, or a file that cannot be
> read is a startup error; the command exits non-zero and `--doctor` reports a
> failed Configuration check without contacting a provider. Earlier versions
> silently skipped such a file and used a lower-priority file or the default, so
> a typo or a broken higher-priority file could go unnoticed. The diagnostic
> names the file, line and key only, never a value. Startup checks only syntax, unknown top-level keys and
> read failures; `${ENV}` expansion and the contents of a preset are still
> validated only when that preset is selected. Fix or remove the reported
> line to continue.

Valid configuration resolves as before: flag, then preset, then config file,
then default, with the same source labels. Sections other than
`[preset.<name>]` are still ignored by the current small parser rather than
treated as configuration, and an extensionless legacy `config` file keeps its
lenient line scan.

## Pack selection

Pack selectors always include an exact version, for example
`nextjs-acme@1.0.0`. CommandAgent searches
`<extension_root>/<id>/<version>` (and the compatible
`<extension_root>/packs/<id>/<version>` layout) before
`<workspace>/packs/<id>/<version>`. Every selected directory must contain a
`pack.sha256` equal to the loaded assist/eval exact-byte hash. A missing pin,
stale pin, `--pack-hash` mismatch, or profile/intent mismatch exits with code 2
before run-start evidence is emitted.

```toml
extension_root = "extensions"

[preset.nextjs_acme_cagentpack]
pack = "nextjs-acme@1.0.0"
profile = "nextjs"
```

## Legacy extensionless config

If no matching value is found in the four `config.toml` paths, top-level lookup
also checks these extensionless files in order:

1. `<workspace>/.commandagent/config`
2. `<workspace>/.anvil/config`

The legacy `.anvil/config` format remains supported exactly as named. It is a
line-oriented `key = value` fallback only for `narration`, `footer`, `stream`,
`prompt_layout`, and `plan_preset`; it does not support presets. Values may be
quoted or unquoted, and `#` starts a comment. Prefer `config.toml` for new
configuration.

## Environment variables

The OpenAI and Anthropic keys and optional `LM_STUDIO_API_TOKEN` are read only
from the process environment and the user-wide credentials store. The Gemini key
checks the process environment first and then a workspace `.env`; see
[Providers](providers.md). The following environment
variables also affect normal user-visible behavior:

| Variable | Effect |
| --- | --- |
| `LM_STUDIO_API_TOKEN` | Supplies an optional Bearer token when LM Studio server authentication is enabled. |
| `NO_COLOR` | Disables ANSI color. It has no `ANVIL_*` alias. |
| `COMMANDAGENT_NO_FOOTER` / `ANVIL_NO_FOOTER` | A non-empty value disables the fixed footer. |
| `COMMANDAGENT_NO_SPINNER` / `ANVIL_NO_SPINNER` | A non-empty value disables the progress spinner. |
| `COMMANDAGENT_NO_MARKDOWN` / `ANVIL_NO_MARKDOWN` | A non-empty value disables terminal Markdown rendering. |
| `COMMANDAGENT_NO_INTERRUPT` / `ANVIL_NO_INTERRUPT` | A non-empty value disables the raw-mode interrupt monitor. |
| `COMMANDAGENT_NO_TERMINAL_TITLE` / `ANVIL_NO_TERMINAL_TITLE` | A non-empty value disables Ultra phase progress in the terminal title. |
| `COMMANDAGENT_NO_BELL` / `ANVIL_NO_BELL` | A non-empty value disables the completion bell for commands lasting at least 10 seconds. |
| `COMMANDAGENT_EVAL_EVENTS` / `ANVIL_EVAL_EVENTS` | Overrides the event JSONL path. |
| `COMMANDAGENT_PLAYWRIGHT_DIR` / `ANVIL_PLAYWRIGHT_DIR` | Adds an explicit Playwright module search directory for the interaction probe. |
| `COMMANDAGENT_COMPLETION_CONTRACT` / `ANVIL_COMPLETION_CONTRACT` | Supplies an external completion-contract path. |
| `COMMANDAGENT_DEV_SERVER_PROBE` / `ANVIL_DEV_SERVER_PROBE` | A false value disables the planner dev-server probe. |
| `XDG_STATE_HOME` | Changes the base used by the default state directory. |
| `HOME` | Supplies user config paths and the fallback state-directory home. |
| `LC_ALL`, then `LANG` | Determines whether the spinner uses UTF-8 frames. |
| `COMMANDAGENT_STEP_WALL_CLOCK_CAP_MS` / `ANVIL_STEP_WALL_CLOCK_CAP_MS` | Sets the operational per-stage wall-clock cap in milliseconds. Precedence is `--step-wall-clock-cap-secs` > this environment value > the preset `step_wall_clock_cap_secs` > the 15-minute default. The value is trimmed and parsed as a `u64`; an unset or unparsable value falls through, and `0` is accepted by the parser. A run with structured stages applies the cap per stage and bounds the whole run by the cap times the stage count; a run without structured stages keeps one cap for the whole step. |
| `COMMANDAGENT_BASH_TIMEOUT_SECS` / `ANVIL_BASH_TIMEOUT_SECS` | Sets the time limit of one Bash command of the model in seconds. Precedence is `--bash-timeout-secs` > this environment value > the preset `bash_timeout_secs` > 180 seconds. Unlike the step time limit above, where an unparsable value falls through and `0` is accepted, zero, a negative, or a non-numeric value is a configuration error in each of the three sources, also when another source wins. A command never runs past the time left for the step: the smaller of the two applies, and the timeout message says which one (`configured limit` or `time left for the step`). The Bash tool description shows the configured value. All parts of one split call share one limit. Stopping the processes of the command's process group takes a short grace time, which can exceed the time left slightly. Dependency installation and verification commands keep their own limits. The time that dependency setup takes inside one call also counts against the limit of that call, so a later part of the same call has less time left, or does not start. |
| `COMMANDAGENT_PACK_DIRECTORY` | Internal handoff for the selected pack directory. Configure it with `--pack` or a preset instead of setting it by hand. |
| `COMMANDAGENT_PACK_ID` | Internal handoff for the selected pack ID. Configure it with `--pack` or a preset instead of setting it by hand. |
| `COMMANDAGENT_PACK_VERSION` | Internal handoff for the selected pack version. Configure it with `--pack` or a preset instead of setting it by hand. |
| `COMMANDAGENT_PACK_HASH` | Internal handoff for the selected pack exact-byte hash. Configure it with `--pack` or a preset instead of setting it by hand. |
| `COMMANDAGENT_UX_DEMO_FAST` / `ANVIL_UX_DEMO_FAST` | Speeds up the `--ux-demo` presentation waits for development and demos. The variable's presence, not its value, is tested. |
| `COMMANDAGENT_SYSTEM_GUIDANCE` | Adds one common guidance text to the system prompt of every provider request of a direct `--prompt` run. Unset or empty changes nothing. See below. |
| `COMMANDAGENT_COMPATIBLE_REASONING_EFFORT` | Declares a reasoning effort for the roles that use the OpenAI-compatible transport (`openai-compatible` and `lm-studio`). Unset or empty sends nothing. See below. |
| `COMMANDAGENT_COMPATIBLE_RETRY_REASONING_EFFORT` | The reasoning effort of the one retry after a cut-off reply, for the executor on the OpenAI-compatible transport. Unset or empty changes nothing. See below. |
| `COMMANDAGENT_COMPLETION_OBLIGATION_REVIEW` | Experimental. `once` asks a generic edit run to review the request's obligations once before its first normal final answer; `once_fresh` runs that review in an isolated fresh session. Unset, empty, or `off` (the default) changes nothing. See below. |
| `COMMANDAGENT_ADAPTER_CONFIG_ROOT` | The operator root: an absolute directory outside the workspace that holds `profile-tools/<id>.json` and `run-budgets/<id>.json`. See [Operator Root, Profile Tools, and Run Budget](profile-tools.md). |
| `COMMANDAGENT_RUN_BUDGET` | Selects a run budget by ID, read from `<operator root>/run-budgets/<id>.json`. Unset means off. See [Run Budget](profile-tools.md#run-budget). |
| `COMMANDAGENT_REQUIREMENT_PLAN` | Experimental. `once` asks a new generic run to write a short requirement plan note before its first implementation step. Unset, empty, or `off` (the default) changes nothing. See below. |
| `COMMANDAGENT_BUDGET_CLOSING` | Experimental. `once` tells a generic direct run once, three calls before its iteration limit, to close out, and keeps a final with an unresolved failed check or write from ending the run as a normal final. Unset, empty, or `off` (the default) changes nothing. See below. |
| `COMMANDAGENT_EARLY_LOW_BUDGET_NOTICE` | Experimental. `once` tells a generic direct run once, when eight calls remain and no tracked file has been changed, to make its most likely change instead of refining scripts; it is guidance only. Unset, empty, or `off` (the default) changes nothing. See below. |

`COMMANDAGENT_EVAL_EVENTS` / `ANVIL_EVAL_EVENTS` names the first run's event file
in a REPL session. When the current stream already contains a `route_confirmed`
event, the next request rotates to the default
`.commandagent/runs/<new id>/events.jsonl` location and the rotated Gate 1 card
prints one line with the new path before confirmation. If that file already
holds a confirmed run from an earlier session, the first request after
reopening rotates this way; reopening with the same variable restores the first
run from that file. A rotated run records one `bash_sandbox_status` event when
sandbox status exists and has no `run_start`.

For `COMMANDAGENT_*` entries, the current name wins. The matching `ANVIL_*`
name is used only when the current name is absent, and emits a one-time
deprecation warning. The legacy names in the table are nevertheless the exact
currently supported spellings.

The four `COMMANDAGENT_PACK_*` names are the exception: they are read directly
and have no `ANVIL_*` legacy name. They are an internal handoff for the selected
pack, not a user-configured setting; use `--pack` or a preset to select a pack.

`COMMANDAGENT_SYSTEM_GUIDANCE` is an opt-in for comparing a common instruction
text. It is read once, from the process environment only, when a direct
`--prompt` run starts; it has no `ANVIL_*` legacy name, and no config file or
`.env` is read for it. The plan entries, the TUI, and `--model-probe` ignore it.
When it is set, every provider request of the run (each turn, the turns after
tool calls, the empty-response fresh retry, native and XML tool protocols)
carries the text once in its "Request guidance" block; when
`--request-pattern jev` adopts a pattern, the text follows that pattern's
guidance under a "Common guidance:" line. The original request, the profile
guidance, the session history, the `request_pattern_resolved` event, and when
jev is called do not change. The value must be UTF-8, at most 8 KiB (8192
bytes), and not only whitespace; otherwise the run fails with an error that
names the variable and the reason but not the value. The text is ordinary
guidance: it grants or removes no tool permission and changes no verification,
completion, acceptance, or budget rule. The run's secret scrub applies to it,
but do not put secrets in it.

`COMMANDAGENT_COMPLETION_OBLIGATION_REVIEW` is an experimental opt-in for
measuring one completion review; it is off by default and is not a coverage or
verification gate. It is read once, from the process environment only, when a
minimal-loop run starts (no `ANVIL_*` legacy name, no config file, no `.env`,
no CLI flag), and a change during the run has no effect.

- Values: unset, empty, whitespace-only, or `off` disables it, and the run is
  exactly the run without the variable: the same provider requests in the same
  order, the same events, stop reason, and assurance, and no new event. `once`
  (surrounding whitespace trimmed, lowercase) enables the in-session review;
  `once_fresh` enables the isolated fresh-session review described below. Any
  other value, including `ONCE` or non-UTF-8 bytes, fails the run before the
  first request with a fixed error that names the variable but not the value.
- Scope: a minimal-loop run (not a plan step) whose effective profile is `generic`, that
  has no completion contract, and in which a Write or Edit succeeded. Only the
  first normal assistant final is considered, after it passed every existing
  check (required paths, the action-prompt check, relative imports), and only
  when at least three loop iterations remain. Plan steps (`PlanRunStep`),
  runs with a completion contract, read-only runs, the automatic
  required-artifact completion, and budget exhaustion are never deferred;
  reads after a write never end the run, and this rule concerns the final
  answer only; the wall-clock cap, cancellation, and every existing failure
  keep priority.
- Behavior: that final is deferred once and the model receives one fixed
  request: list up to five obligations the original request states, map what
  was already confirmed, choose one or two important unconfirmed boundary,
  error, or output-format inputs, derive the expected result from the request
  rather than the implementation, run them with the already allowed tools, and
  fix only an observed contradiction. The next normal final passes the
  existing checks again and ends the run with that new answer; the deferred
  answer is never returned. What the model says about the review (for example
  that it covered everything) neither releases nor blocks it. There is no
  second request, no extra iteration, and no reset of an existing counter.
- `once_fresh` (Issue #1123): the same first normal final is deferred, but the
  review runs in an isolated fresh `SessionSnapshot::new()`. The host builds the
  only messages that session holds — the original request, the changed-file
  list and a bounded, scrubbed excerpt of the changed region, and a short
  summary of observed successful `Bash` commands — so the review never sees the
  implementation conversation. The fresh session sends the same model exactly
  one request — one actual send, with no retry and no redirect followed, even
  when `--chat-retries` is higher — through a restricted registry that displays
  and accepts only `Read`. Review events carry no provider free text (response
  id, model id, fingerprint, service tier, finish reason) and no provider-origin
  event, while the structured turn duration and the opt-in provider trace stay.
  The initial version runs no `Bash`: `Bash`, `Write`/`Edit`, build,
  test, and workspace-script calls are refused and reported as unverified, so a
  review never reaches a shell or mutates the workspace, and the parent
  `--allow` policy still applies without being re-granted. Its bounded, scrubbed
  advisory returns to the main session through the same pending-feedback slot
  `once` uses; a refusal or timeout is reported as unverified, and a wallet
  failure still goes to the existing gate. No new sandbox mechanism is added.
- Host observation: after the request the host counts successful Write/Edit
  calls and non-substituted Bash results, using the existing execution-progress
  classification, not the tool status, and drops successful Bash observations
  older than the latest successful edit. A non-zero exit, a tool error, or a
  policy rejection is not counted as successful, and none of them becomes a new
  blocker. A successful command proves only that it ran: it may be an `echo`,
  unrelated, or a wrong self-written check, and a negative test may correctly
  exit non-zero. The model's self-report is not evidence either.
- Events: the run records `completion_obligation_review` with `phase`
  `triggered`, `closed` (`reason` `next_final`, or
  `scope_exit_before_next_final` when the run ended another way), or `skipped`
  (a fixed reason), plus numbers such as `iteration`, `remaining_iterations`,
  `prompt_version`, and `successful_bash_since_latest_edit`. It never copies
  the prompt, a command, model text, tool output, or a secret, and has no
  coverage or verification-passed field. Existing events, stop reasons, the
  summary's `assurance_level=reduced`, and acceptance and release gates do not
  change.
- Cost: the review normally adds one to three provider calls, but this is not
  guaranteed; the model may use more of the remaining iterations, up to the
  existing limit. Whether the review improves correctness is unmeasured.

`COMMANDAGENT_REQUIREMENT_PLAN` is an experimental opt-in that asks the model
to state the request's obligations and the expected results of a few small
checks before it implements anything. It is off by default. The note is the
model's own unverified memo: the host checks only its shape and size, never
whether it is correct or complete, and it is not a coverage, verification, or
acceptance gate. It is read once, from the process environment only, when a
minimal-loop run starts (no `ANVIL_*` legacy name, no config file, no `.env`,
no CLI flag), and a change during the run has no effect.

- Values: unset, empty, whitespace-only, or `off` disables it, and the run is
  exactly the run without the variable: the same provider requests in the same
  order, the same events, stop reason, and assurance, and no new event. `once`
  (surrounding whitespace trimmed, lowercase) enables it. Any other value,
  including `ONCE` or non-UTF-8 bytes, fails the run before the first request
  with a fixed error that names the variable but not the value.
- Not combinable: `once` together with
  `COMMANDAGENT_COMPLETION_OBLIGATION_REVIEW=once` fails the run before the
  first request with an error that names only the two variables. With this
  variable off, the completion obligation review works exactly as before.
- Scope: a new minimal-loop run (not a plan step) whose effective profile is
  `generic`, that has no completion contract, that does not continue an earlier
  conversation, and in which at least four loop iterations remain after the
  first request. Plan steps (`PlanRunStep`), other profiles, runs with a
  completion contract, resumed or follow-up turns, runs on a provider client
  that parses XML tool calls before the host (Ollama), and runs with less budget are
  skipped. It is never enabled in the middle of a run.
- Request: the first request alone carries one fixed guidance message. It asks
  for a `<requirement_plan>` JSON block at the start of the first reply with up
  to five obligations the request states (`id`, `stated_requirement`,
  `expected_behavior`, `assumption`) and up to two check examples
  (`obligation_id`, `input_outline`, `expected_outcome`,
  `reason_from_request`), with the expected results decided from the request
  before any implementation and ambiguities written as assumptions. The reply
  may continue with normal work and tool calls.
- Limits: the block may hold at most 8 KiB (UTF-8) and the normalized note at
  most 2048 characters, with one to five obligations and zero to two examples.
  Only those fields are accepted, ids must be unique, and every example must
  name an existing obligation. A missing block, a block that does not open the
  reply, malformed or truncated JSON, an unknown field, a duplicate id, a
  dangling reference, or an oversize block discards the whole note (it is never
  cut down to fit); the run continues without a note and the note is never
  asked for again.
- Handling: the host takes the block out of the first reply before any XML tool
  call is extracted or any tool runs. Nothing inside the block, and nothing
  after an unclosed block, is read as a tool call; a second, nested, or
  unclosed block in the first reply also makes the note invalid. A provider
  client that parses XML tool calls out of the reply itself before the host
  sees it (today only the Ollama client) never starts the plan: the run is
  skipped with `reason` `provider_unsupported`, no guidance is sent, and the
  run is exactly the run with the variable off. This is a limitation: every
  Ollama run is excluded, including runs that use native tool calls. LM Studio,
  OpenAI-compatible endpoints such as OpenRouter, OpenAI, and Gemini are not
  excluded. The kept note passes the
  run's secret scrub, lives only in memory for that run, and is never written to
  the session, a file, or the runtime namespace; a resumed or follow-up turn does
  not get it back. Each later request of the run carries it exactly once, right
  after the original request, as assistant-side context with a fixed header
  saying it is the model's own unverified memo and that the original request and
  later user corrections take precedence. It is never joined to the system
  prompt and never replaces the request, a tool result, or pending feedback;
  history compaction and the empty-response fresh retry keep it, and it adds no
  retry. A later user message makes the note stale and it is no longer sent; the
  run does not plan again.
- Planning turn: when the first reply is only a valid block (no tool call and no
  other text), that reply counts as one existing iteration and provider call and
  the run moves on. No iteration is added or returned, and no existing counter
  is reset. Failures, timeouts, cancellation, and budget exhaustion stay what
  they are.
- Events: the run records `requirement_plan` with `phase` `requested`,
  `captured`, `skipped`, or `released`, a fixed `reason`, `prompt_version`,
  `iteration`, `remaining_iterations`, `obligation_count`, `example_count`,
  `note_chars`, and `plan_only_turn`. `captured` means the shape was valid, not
  that the note is right. The event never copies the note, the request, example
  values, tool output, a secret, an unknown key name, or a parser message.
  Existing events, stop reasons, assurance, and acceptance and release gates do
  not change; a successful self-written example or the model saying everything
  was checked raises nothing. Whether the note improves correctness is
  unmeasured.

`COMMANDAGENT_BUDGET_CLOSING` is an experimental opt-in for the end of a
generic direct run's iteration budget. It is off by default and is not a
verification, acceptance, or success gate. It is read once, from the process
environment only, when a minimal-loop run starts (no `ANVIL_*` legacy name, no
config file, no `.env`, no CLI flag), and a change during the run has no
effect.

- Values: unset, empty, whitespace-only, or `off` disables it, and the run is
  exactly the run without the variable: the same provider requests in the same
  order, the same events, and the same stop reason, with no new state or
  event. `once` (surrounding whitespace trimmed, lowercase) enables it. Any
  other value, including `ONCE` or non-UTF-8 bytes, fails the run before the
  first request with a fixed error that names the variable but not the value.
- Scope: a minimal-loop run with no step kind, no phase scope, and no recovery
  obligation, whose effective profile is `generic` and that has no completion
  contract. Plan steps (`PlanRunStep`), recovery runs, the final acceptance
  repair, other profiles, and runs with a completion contract keep no state
  and emit nothing. No effort, model, provider, or task wording changes it.
- Notice: when the calls left, counting the current one, reach three, the
  request that is actually sent carries one fixed notice (prompt version 1):
  three calls remain; start no new improvement or rewrite; make any remaining
  change minimal and run one check; if the check succeeds, report the changed
  files, the check, and its result without calling a tool; if it failed or
  could not run, do not claim success and report what remains. Existing
  feedback for that request stays and the notice follows it. On an
  empty-response fresh-session retry the notice is the only feedback and the
  retry still sends no earlier history. The notice is recorded only when a
  sent request carries it and that request was handed to the client (also
  when the call is interrupted afterwards; a cancel before the client is
  called records nothing), at most once per run, and never when the
  iteration limit is three or less. Tools and permissions do not change.
  One cancel behavior changes, for that request only: when the provider call
  has already returned interrupted before its worker reached the client,
  the worker no longer sends the request late.
- Ledger: from the start of the run the host keeps unresolved failures in
  memory. A Bash call that ran (not refused or replaced by policy) and that
  the existing execution-progress classification counts as not successful is
  resolved only by a later success of the same command. A Write or Edit that
  ended in a recoverable error or rejection is resolved only by a later
  success that matches it: the same Edit (path, `old_string`, `new_string`,
  `replace_all`), the same Write (path and content), or a Write to the same
  path whose content contains the failed Edit's `new_string` and no longer
  contains its `old_string` (never when `new_string` contains `old_string`).
  Paths are compared after the tools' normalization and rebuilt from their
  components, so `a//b`, `a/./b`, and `a/b` are one target; `..` is not
  resolved. A Bash call the tool layer refuses before running it (an
  engine-private or sensitive path, a missing argument, a path confinement
  refusal, or a protected path, recognized by the error's type or by the
  host's own words at the start of the message) is counted as refused, not
  as a failure; a timeout or any other error of a command that may have run
  stays a failure, whatever its command or output says. An unrelated command, a
  write to another path, another edit of the same file, a read, a later write
  alone, or anything the model says (including "fixed" or "not finished")
  resolves nothing. A failure that cannot be identified stays unresolved.
  Bash refused by policy is neither a failure nor a success; only its count
  is kept.
- Guard: after the notice, a normal final that passed every existing check
  (required paths, the action-prompt check, relative imports, the completion
  obligation review) is not returned while one failure remains, however many
  finals came before. The answer is removed, one fixed feedback asks to fix
  the failure and pass the same check or report the work as unfinished, and
  the loop continues inside the existing budget. No call, iteration, time, or
  retry is added; when the budget runs out the run fails through the existing
  budget exit, whose reason is chosen by the existing order. Reads after a
  write never end the run, and this rule concerns the final answer only;
  finals before the notice and other existing stops are judged as before.
- Events: the run records `budget_closing` with `phase` `notice`,
  `final_deferred`, `final_accepted`, or `exhausted_after_notice`, a fixed
  `guard_reason`, `prompt_version`, `iteration`, `iteration_limit`,
  `remaining_calls`, `unresolved_bash_failures`, `unresolved_write_failures`,
  `resolved_failures`, `policy_rejected_bash`, and `final_deferrals`. Other
  failures (provider errors, timeouts, max length, cancellation) emit neither
  `final_accepted` nor `exhausted_after_notice`. The event never copies a
  command, a path, content, model text, tool output, or a secret.
- Meaning and cost: `final_accepted` means only that no failure was left in
  the ledger; a successful command proves only that it exited successfully,
  and the guard is not evidence that the work is correct. Deferred finals can
  make a run use more of its existing budget than with the variable off.
  Whether the notice improves correctness is unmeasured.

A separate, always-on notice is not controlled by this variable. In a plain
direct `generic` run without a completion contract, when at most three calls
remain (counting the current one) and the workspace already has live edits, the
loop adds one short wrap-up notice to that request. It is guidance only: it
never defers an honest final answer, never forces a stop, and relaxes no gate.
With the variable unset, empty, or `off` the run still receives it as described;
when `once` is active the new notice stays silent, so a run never gets both.
The `post_edit_low_budget_wrap_up` event records it once when the request was
sent.

`COMMANDAGENT_EARLY_LOW_BUDGET_NOTICE` is an experimental opt-in for a
separate, earlier notice. It is read once from the process environment when a
run starts; it has no `ANVIL_*` legacy name, and no config file, `.env`, or CLI
flag is read for it. Unset, empty, `off`, or whitespace-only keeps the default
and changes no request, event, or stop reason. `once` enables it; any other
value (including `ONCE` or non-UTF-8 bytes) fails the run before the first
request with an error that names the variable but never its value.

- Scope: the same plain direct `generic` minimal-loop run as the always-on
  notice: no step kind, phase scope, recovery obligation, completion contract,
  or admitted profile tools, and not a structured-stage run. It also stays
  completely silent while `COMMANDAGENT_BUDGET_CLOSING=once` is active, so one
  run never carries both opt-in notices.
- When: on the first request with at most eight calls left (counting that
  request) while the iteration limit is above eight and more than three calls
  remain, and only when no tracked file differs from the start-of-run snapshot.
  That covers both a workspace with only untracked additions and one with no
  diff at all; the same fixed text serves both, so it never claims that a file
  was added. A workspace with a tracked-file change gets no early notice and
  keeps the always-on three-call notice. A non-Git workspace has no such
  comparison and keeps today's behavior.
- Text and effect: the fixed English notice states the exact count and asks the
  model to make its most likely change to existing code now instead of
  refining scripts or exploring further, then verify it once. It is guidance
  only: it never stops the run, never forces an edit, never defers an honest
  final, and relaxes no gate. Step 1 (`post_edit_wrap_up`) owns a request
  whenever its nudge is queued; the early notice skips that request without
  being marked delivered, so it can fire on the next one.
- Interaction: after the early notice was sent, the always-on three-call notice
  stays silent unless a tracked file changes afterwards; if one does, it fires
  once under its usual rule. The early notice also records only when the
  request reached the client (a cancel before the client records nothing).
- Event: a dispatched early notice records `pre_edit_low_budget_wrap_up` once
  with `prompt_version`, `iteration`, `iteration_limit`, and `remaining_calls`
  only; it never copies a path, content, command, model text, tool output, or
  secret.

`COMMANDAGENT_COMPATIBLE_REASONING_EFFORT` declares how hard an
OpenAI-compatible server should reason. It is read from the process environment
only (no `ANVIL_*` legacy name, no config file, no `.env`) when a provider
client is built, and every clone, worker, and transport retry of that client
sends the same value. It has no CLI flag.

- Scope: every role whose provider resolves to the OpenAI-compatible transport,
  that is the generic `openai-compatible` provider and `lm-studio`, for the
  executor, the planner, and the classifier alike. Ollama native, OpenAI, and
  Gemini roles never send it, and its value never stops them from starting.
- Values: one of `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, or `max`,
  in lowercase, after surrounding whitespace is trimmed. Case and aliases are
  not converted. Unset, empty, or whitespace-only sends no field, so the
  request is exactly the one sent without the variable. Any other value
  (`LOW`, `true`, an unknown word, non-UTF-8 bytes) fails before the first
  request with an error that names the variable and the accepted words but
  not the value.
- Wire: Chat Completions (`--api chat-completions`) adds a top-level
  `"reasoning_effort": "<value>"`; Responses (`--api responses`) adds
  `"reasoning": {"effort": "<value>"}`. Nothing else in the request changes:
  `max_tokens` and `max_output_tokens` stay, and no OpenAI-only field or
  Ollama `think` field is added.
- Unsupported values: CommandAgent checks its own vocabulary only. It does not
  ask the server which values the model supports and does not special-case
  model or host names. When the server rejects the value (for example HTTP 400
  for a word the model does not offer), the turn fails as an ordinary
  non-retryable provider error; CommandAgent does not resend without the field,
  with a different effort, through another API, or as `think`.
- Other settings: `--think` still controls only Ollama native roles, and
  `COMMANDAGENT_OPENAI_REASONING_EFFORT` still applies only to the `openai`
  provider; neither falls back to this variable, and this variable does not
  fall back to them.
- Evidence: `--doctor` reports `config.compatible_reasoning_effort` per role as
  `declared`, `omitted`, `not_applicable`, or `invalid` (an invalid value used
  by a compatible role fails the check), and the headless summary records the
  same declaration under `model_metadata.compatible_reasoning_effort`. Both
  describe what CommandAgent sends, not what the server applied
  (`server_support_verified` stays `false`). When a value is sent, the
  `provider_request` event adds `requested_reasoning_effort`,
  `reasoning_effort_source` (`env`), and `provider_role`.

For example, with an OpenAI-compatible executor and a native Ollama planner:

```bash
COMMANDAGENT_COMPATIBLE_REASONING_EFFORT=low commandagent \
  --provider openai-compatible --base-url http://127.0.0.1:11434/v1 \
  --model glm-5.3-flash:cloud \
  --planner-provider ollama --planner-model <planner-model> \
  --prompt '<request>'
```

The executor sends `reasoning_effort: "low"`; the Ollama planner keeps its own
`--think` setting and receives no effort field. If the planner also used
`--planner-provider openai-compatible`, it would send the same `low`.

### A lower effort for the retry after a cut-off reply

A reply is cut off when the provider marks it so (`finish_reason=length` or its
equivalent) or when it reaches `--num-predict`. A thinking model can spend that
whole limit on reasoning, and the same request then tends to do it again.
`COMMANDAGENT_COMPATIBLE_RETRY_REASONING_EFFORT` sets a lower effort for the
request right after a cut-off reply without a tool call. A resend of that
request keeps it; after one reply, later requests use the normal effort again.

- Values: the same words as `COMMANDAGENT_COMPATIBLE_REASONING_EFFORT`, read the
  same way (process environment only). Unset, empty, or whitespace-only changes
  no request. An invalid value stops a compatible executor before its first
  request.
- **Try the value once first.** Accepted values differ between models: a served
  model can accept `low` and answer HTTP 400 to `medium`. That answer ends the
  run, and here it would come only in the middle of one, at the first retry.
- Only the executor on the OpenAI-compatible transport sends it. It is not sent
  when `COMMANDAGENT_COMPATIBLE_REASONING_EFFORT=none` switched thinking off, or
  under a run budget, which compares the effort.
- `--doctor` shows the value in `config.compatible_reasoning_effort` and warns
  when no request would use it.
- A server that reports neither a finish reason nor token counts gives nothing
  to recognize a cut-off reply by; such a reply is handled as a complete one.

## Inspect the effective configuration

Start the TUI and run `/status`. The startup banner and status card show key
resolved values and their sources, including `flag`, `preset:<name>`,
`config:<file>`, inferred/default sources, timeout source, footer, stream, and
prompt layout.

Use this view before diagnosing an unexpected model, profile, layout, timeout,
or display mode. The view does not display API keys; never print key values to
diagnose configuration.
