# Panic boundaries

Status: fixed design rule (2026-07-30)

CommandAgent treats model output, workspace artifacts, evidence, runtime
configuration, provider responses, and operating-system results as untrusted
run input. A failure while handling those values must become a typed error,
verification failure, violation, or honest terminal event. It must not unwind
the process.

## Layers where panic is permitted

Panic-producing `unwrap`/`expect` is permitted only when all input is owned by
the repository and failure proves a programmer invariant:

1. tests, fixtures, and snapshot construction;
2. shipped static definitions such as literal regular expressions;
3. embedded fixed manifests whose parsing and validation are exercised by CI;
4. operations whose type contract is infallible for the supplied
   repository-owned value, with the reason stated at the call site.

These failures belong to code review and CI. They must not be converted into a
model-attributed run class.

## Layers where panic is prohibited

The following production boundaries must return typed failure:

1. adjudication and terminal-reason selection;
2. completion and assurance projection;
3. profile registry resolution from runtime configuration;
4. comparators parsing or binding model/workspace/evidence values;
5. filesystem, process, network, environment, and provider operations.

A collection access guarded by a local predicate is lower risk, but it is not
a new permitted layer. Such sites should migrate to explicit match/typed
failure when touched. The E-5e baseline and the bounded remainder are recorded
in `workspace/management/runs/e5e-debt-audit.md`.

## Terminal redaction limits (Issue #1613)

The CLI and GUI terminal stderr paths use one exact-value redaction entry that
unions every readable catalog and fails closed with
`message withheld (terminal redaction unavailable)` when a catalog cannot be
read or was not built (a refused credentials store may add its value-free
collection reason to that sentence).

Known limits, kept as behaviour limits rather than weakened gates:

- **Hook replacement gap.** While the process-wide hook is being swapped in
  (at startup and while a guarded boundary is installed or removed), the
  standard hook is briefly active. A panic on another thread during that
  instant can still reach the standard hook and print raw text. The gap
  already exists today and cannot be removed through the stable panic hook
  API; normal runs swap only a few times.
- **Credential start before the hook is installed.** `bootstrap_cli()` and
  `bootstrap_gui()` run before the process-wide hook is installed. A panic
  inside that credential start still prints through the standard hook; it is
  not routed through the terminal-redaction entry.
- **Configuration staging and other threads.** While configuration is being
  resolved, the main thread holds staged values in its own thread-local
  `STAGING`; another thread cannot see that staging. Base values (held values,
  credentials store, built-in provider keys, and key variables named by
  `--api-key-env` / `--openai-compatible-api-key-env`) are in the process
  base. A key variable whose name is chosen inside a preset is not known until
  configuration resolution finishes; macOS startup handoff covers it when the
  arguments were read correctly.
- **Config error pre-scrub overlap.** Configuration rejection messages are
  pre-scrubbed through `STAGING` alone before the final error line is redacted.
  If a staged value is a prefix of a different base value, the remaining
  characters of the base value can still appear; the final-line entry cannot
  reconstruct a value already partially replaced.
- **Abort paths keep their endings.** A second panic in a `Drop` during
  unwinding aborts as today; a panic inside a thread-local destructor aborts as
  today; and a panic inside a panic hook reaches the standard fixed abort
  message and location. Only printed text is redacted; process endings are
  unchanged. An abort inside the CLI panic boundary on the owner thread shows
  neither message nor location because the boundary hook only records that
  thread, which is unchanged.
- **Thread identity.** The hook redacts the thread name and always prints the
  panic location. Rust's current numeric thread id in the panic line is not
  available through a stable API and is omitted. The empty line that the
  standard hook prints before the panic text is not printed either.
- **Exact values only.** Matching is exact against registered values, same as
  record redaction. A value whose spelling changes (URL percent-encoding,
  JSON escapes) or is split across formatted lines/causes is not decoded or
  reconstructed. Values shorter than 8 characters are not registered and are
  not redacted. On an argument error clap shows only the part before the first
  `=`. That part is also redacted when it is 8 characters or longer; a shorter
  part can still appear. `--allow` is split at `,`, so on an error only one part
  of the value is shown and it is not matched against the whole value. A key
  value that is not valid text is not registered, so its readable part can
  appear in an argument error when the same value is also written as an
  argument.
- **Backtrace.** `Backtrace::capture()` output is passed through the same
  entry; when the entry is unavailable no backtrace (or backtrace note) is
  printed.
- **GUI per-root dotenv.** `gui_server` uses the startup base, the configured
  compatible key env, and any registered scopes. Per-root workspace `.env`
  values exist only in per-request projections and are not part of the
  process-wide terminal catalog.
- **GUI trial token.** The GUI server's trial token is not in the values for
  its terminal; the same value written as an argument can appear in an
  argument error.
- **Shell completion entry.** The shell completion entry (`COMPLETE` in the
  environment) prints its own error before the argument handling, outside this
  redaction; a value placed in that variable can appear.
- **Workspace `.env` before configuration completion.** A workspace `.env`
  value enters the catalog only after the configuration files have been read.
  On an argument error or a configuration-file error, that value is not yet in
  the catalog and can still appear raw.
- **Argument key-env names.** Only the names given to `--api-key-env` and
  `--openai-compatible-api-key-env` are picked from the argument list; the
  values of the whole environment are never scanned.
