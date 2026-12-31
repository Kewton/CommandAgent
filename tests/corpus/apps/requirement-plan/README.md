# Issue #945 requirement plan fixtures

`fixtures/plan.json` holds synthetic scripted runs for the experimental
`COMMANDAGENT_REQUIREMENT_PLAN` opt-in. Every row is synthetic: the request
text, the files, the commands, the notes, and the model replies were written
for this corpus. No benchmark task text, grader, expected value, or generated
code is included.

`tests/requirement_plan.rs` reads each row, replays the script through the
public minimal loop with a mock `ChatClient`, and compares the keys the row's
`expect` object sets.

- `default-off-*` rows (unset, empty, `off`) pin the behavior of source
  `c9f88d35`, recorded before the requirement plan existed: the provider
  request digests (serialized messages plus the native-tool flag, with the
  workspace path and `elapsed_ms` normalized; the workspace runs at the
  canonical temp path, and the spaces BSD `wc` puts before a count are
  dropped), the event-name sequence, the
  provider call count, and the outcome. No `requirement_plan` event appears.
- `once-captured-native` / `once-captured-xml`: the first request alone
  carries the fixed guidance; the block is taken out of the first reply before
  its tool call runs (`captured` precedes the first `tool_execute`), and the
  next request carries the note once as assistant-side context after the
  unchanged request, even though the tool-call preamble is cleared.
- `once-plan-only-turn` / `once-plan-only-turn-xml`: a reply that is only a
  valid block is one planning turn inside the existing iterations.
  `once-budget-after-plan-only-turn` keeps the five provider calls of the
  budget-end golden and its failure.
- `once-missing-block`, `once-invalid-unknown-field`, `once-oversize-block`,
  `once-question-without-block`: no note, no second request for one, and the
  same outcome and event names as the matching golden row.
- `once-xml-unclosed-tool-tag` / `once-xml-closed-invalid-tool-tag`: a tool
  tag inside a broken or unclosed block never runs (`leak.txt` is never
  written), while the off golden shows the same text executing it.
- `once-fresh-retry`, `once-compaction`, `once-pending-feedback`: the note
  stays exactly once through the empty-response fresh retry, history
  compaction, and pending host feedback.
- `once-remaining-three-skips`, `once-profile-not-generic`,
  `once-completion-contract`, `once-resumed-conversation`: excluded runs equal
  the same script with the plan unset; `once-remaining-four-applies` is the
  boundary that still applies.
- `once-xml-valid-then-closed-block`, `once-xml-valid-then-unclosed-block`,
  `once-xml-invalid-then-closed-block`, `once-xml-invalid-then-unclosed-block`,
  `once-xml-nested-block`, `once-native-valid-then-unclosed-block`: a second,
  nested, or unclosed note region in the first reply makes the note invalid;
  no region text (and nothing after an unclosed one) reaches the tool parser,
  `leak.txt` is never written, and the legitimate Write outside every region
  (or the independent native call) still runs.
- `once-xml-string-close-valid`, `once-xml-string-escapes-valid`: a closing
  tag and a tool-like tag inside a JSON string (with escaped quotes and
  backslashes) are data: the block is one valid note and only the Write
  outside it runs. `once-xml-string-close-unclosed`,
  `once-xml-string-close-nested`, `once-xml-unterminated-string`,
  `once-native-string-close-unclosed`: when the boundary cannot be settled the
  region runs to the end of the reply, the note is invalid, and nothing inside
  reaches the tool parser.
- `once-max-length-plan-turn`: the output-length guard counts a planning turn
  that hit the output limit, so `max_length_no_tool_call_repeated` stops at the
  same reply as with the plan off. The two runs are compared on meaning:
  the first stop line with only its `total_duration_ms` value masked, the
  `loop_stop` reason, count, and limit, and the provider request count must
  all be equal, and the planned `greeting.txt` is written in neither. The
  duration is the wall-clock time each run measured, so it differs between
  independent runs and is not compared across them. It still has to be a
  number, and the same number in the stop line and in
  `max_length_no_tool_call_duration_ms`. The guard's own sum and its reset after
  a successful Write/Edit are checked with fixed durations in the issue #440
  unit tests.
- `once-last-provider-failure`, `once-last-normalization-failure`,
  `once-last-fatal-tool`, `once-last-cancel`: a failure or cancellation in the
  last iteration is released as `run_failed` or `run_interrupted`; only the
  loop's own budget-exhaustion path is `budget_exhausted`.
- `once-cancel-after-capture`: cancellation stays a failure.
- `once-self-claimed-verified` / `once-wrong-expectation`: a model claim or a
  wrong expectation changes no existing outcome or event.
- `once-client-parses-xml`, `once-client-parses-xml-text-mode`: a client that
  parses XML tool calls before the host (the mock reports
  `parses_xml_tool_calls_before_host`, as the Ollama client does) is skipped
  with `provider_unsupported` and equals the same script with the plan unset.
  Every Ollama run is excluded, native ones included; LM Studio,
  OpenAI-compatible (OpenRouter), OpenAI, and Gemini clients report false and
  still plan.

Observation limits: the rows prove the host mechanism only. `captured` means
the block had the right shape, not that the obligations or expected results
are right, and nothing here measures whether a note improves correctness. The
mock replies never pass through a real provider response parser.

## Issue #1661

The Bash tool description now ends with the time limit of a command, so
the `request_digests` of the rows `default-off-unset-xml` and
`default-off-explicit-xml-unclosed-block` were recorded again. Nothing else in `fixtures/plan.json`
changed. The sha256 of the file before this was
`1b165b6af0f1fb7f0b64ba7f7a5fa0dfb73e1554d780b0b2783a03eb070d00a4`.
