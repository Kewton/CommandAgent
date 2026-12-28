# Next.js Create Profile Contract

Status: **fixed (2026-07-31)**

This is the retrospective fixed contract for the admitted `nextjs × create`
profile. Sections 1–5 document the implementation as it existed at sealing;
they do not change its checks, evidence, assurance, prompts, or capability
band. Sections 6–7 fix the T1 testimony gate, its staged assurance treatment,
and transparent measurement labels.

## 1. Scope and deliverables

The profile generates a runnable Next.js application with one route-bound
task implementation. The canonical create path is an App Router scaffold in
the workspace root, consisting of `package.json`, TypeScript and styling
configuration, `src/app/layout.tsx`, `src/app/page.tsx`,
`src/app/globals.css`, and `src/app/global.d.ts`. Exactly one supported
`tailwind.config.*` path is selected when the Tailwind stack is used.

`package.json` must retain coherent `next`, `react`, and `react-dom`
dependencies, `scripts.build = "next build"`, and deterministic `dev` and
optional `start` scripts on the requested port (3011 when no port is
declared). The task-specific implementation must be connected to an actual
Next.js route; an unimported component, scaffold alone, package metadata
alone, or a build-only shell is not a completed application.

The manifest is currently admitted and its create plan has four phases:
project setup, core implementation, contract wiring, and build verification.
The final phase is verification-only.

## 2. Meaning of `full` and the shared required-checks decision

`full` means that the production build boundary and route-bound implementation
are established and, for a Next.js create request, the required checks on the
Gate 1 card and in the verdict are the same set. One shared profile decision,
`required_checks(intent, request)`, is called by both the Gate 1 card and final
acceptance; the verdict reads that table from the profile rather than choosing
from goal words or an independent profile branch.

For Next.js create the default required checks are `build`, `browser_route`,
`interaction_state`, and `T1_testimony`. The real browser route probe and the
interaction state check are required by default in English and Japanese,
including wordless requests such as a quiz, calculator, counter, dashboard,
todo, form, or timer, and requests that do not name an interactive element.
Plan or phase model text never lowers the required checks. The only case that
requires less than before is an accepted final closed static shape whose plan
phase text contains browser words (for example `Create a static page` with
phase text `Verify in the browser`): the old word rule required browser and
interaction, while the shared request-only decision keeps `browser_route` and
drops `interaction_state`. If the opened screen contains any interactive
element, that case stays `partial` naming
`required_check_not_run:interaction_state`.

The same table decision adds `interaction_state` to a table that has
`browser_route` when the merged required capabilities or required evidence
(goal, profile promotion carry-over, and the bound contract) contain an old
interaction requirement name (`stateful_interaction`, `user_input_or_action`,
`visible_state_change`, `browser_interaction`, and the other names from the old
interaction list). Contract evidence names count like capabilities. Tables
without `browser_route` keep the existing capability/word fallback behavior
unchanged. The Gate 1 card calls the same table function with the configured
contract read through the same flag-then-environment loader as the verdict; an
unreadable configured contract keeps `interaction_state` on the card. The
verdict uses the bound contract and may require more checks than the card, but
never less for the same contract. When the verdict adds a check the card did
not list, the acceptance sheet shows the id with the reason `check added by
the contract's requirements` (Japanese: `契約の求めで増えた確かめ`). Final
`ultra_final_acceptance` and `plan_final_contract` events carry the added ids
in `contract_added_checks`; older events without the field read without that
line. Direct `/plan-run` has no card and does not show the line.

### Final closed static shapes

`interaction_state` is dropped only when the whole request is exactly one of
these final accepted shapes (ASCII case-insensitive for English; only one
optional terminal `.` / `!` for English, `。` / `!` for Japanese; nothing before
or after, and no extra word, clause, punctuation, or whitespace):

- English: `[Create|Build|Make] [a|an|the] [Next.js|nextjs] static (page|site|website)`
- Japanese: `[Next.js で|Next.jsで] 静的な(ページ|サイト)を(作って|作成して)(ください)`

This list is final and must not grow later. Any other request keeps both
`browser_route` and `interaction_state`, including negations, contrasts,
trailing clauses or text, extra words, requests such as `Create a static about
page`, `about page` without `static`, and static words used with another
meaning (`static typing`, `static analysis`, `static assets`). An accepted
shape with an inferred capability also keeps both checks.

After the route is opened, the screen check counts interactive elements. If any
exists, the static shape does not drop interaction in the verdict: the gate is
`partial` and names `required_check_not_run:interaction_state`.

## 3. Existing checks and required evidence

### 3.1 Profile and build checks

The profile manifest currently binds these registered checks:

| Phase | Existing check | Existing purpose |
|---|---|---|
| project setup | `package_json_port_script` | The development command uses the bound port. |
| project setup | `package_json_script_matches` | The package build script is `next build`. |
| project setup | `scaffold_files_present` | The canonical scaffold paths exist. |
| contract wiring | `hook_attribute_present` | The route page exposes the primary, restart, and state hooks required by the current manifest. |
| build verification | `next_build_verify` | The production Next.js build succeeds. |

Final profile verification also checks dependency coherence, the selected
entrypoint and App Router layout, TypeScript aliases and compiler settings,
CSS side-effect imports, relative-import closure, client-component
requirements, and styling-toolchain coherence. The acceptance contract binds
`build_command_or_dependency_missing_boundary`; a missing dependency boundary
is an honest failure condition, not a substitute for a successful delivery.

For `/plan-run`, the final verification runs the production build once more at
the end when the profile's required-check table contains `build`; step builds
never count as that final build. It uses the existing build-verifier lifecycle
and records, and the extra build can add up to about 2 minutes
(`DEFAULT_VERIFY_TIMEOUT` 120 s). A failed, interrupted, or timed-out final
build fails the run and prevents `full`. A dependency-missing, blocked, or
policy-rejected final build is not pushed as a command failure: the run stays
`partial` naming `required_check_not_run:build` (and `/plan-run` still returns
success), never `full`. On `/plan-run`, a build that ran and failed with a
missing dependency (for example `Module not found`) is reported as not-run
(`required_check_not_run:build`) and stays `partial`, never `full`. Other
profiles whose required table has no `build` never run this extra build.

### 3.2 Route and implementation evidence

`nextjs_route_evidence` requires a non-empty recognized route entrypoint in
the route-bound source closure. Application-like goals also bind the
`implementation` obligation, which scaffold, setup, style, verification, and
acceptance-evidence files cannot satisfy by themselves.

Capabilities inferred from the goal add their existing source and runtime
evidence. Examples include:

- stateful interaction: implementation, visible surface, input handler,
  state update, interactive UI, and non-static screen evidence;
- start or restart flow: an implementation and visible/input surface plus
  restart or recoverable-state evidence;
- player/user control, challenge, progression/score, failure/collision, and
  persistence: the corresponding route-bound source evidence.

This source evidence is a prerequisite, not a replacement for an applicable
browser probe.

### 3.3 Browser readiness and interaction evidence

For an applicable interactive contract, the release gate consumes actual
`browser-readiness.json` and `browser-interaction.json` observations (including
their supported historical filenames). Readiness passes only when the route
was rendered, rather than from HTTP success alone.

For a Next.js create whose required checks omit `interaction_state` (an
accepted final closed static shape on a screen with no interactive element),
the gate runs a screen-only Playwright probe. It opens the route without
requiring an interactive surface or state change, and writes a separate
internal evidence file `browser-screen.json` with fields `ok`, `status`,
`screen_rendered`, `interactive_elements`, `steps`, `failure_kind`, and
`remediation`. It never writes or mirrors `browser-interaction.json` or the
interaction evidence filenames. Interaction evidence readers continue to read
only the interaction filenames and always classify or read screen-only evidence
as `Unavailable`.

The screen check shares one interactive-element selector with the existing
interaction probe:
`canvas, button, [role=button], input, select, textarea, [contenteditable],
[data-anvil-action], [data-anvil-state], summary, [role=checkbox],
[role=switch], [role=tab]`. Links do not count as interactive elements. A
`div` (or other element) that only has a click handler and no semantic role or
listed attribute cannot be detected by this selector; this is a known limit of
the mechanical screen check.

The screen-only probe has a fixed upper bound of 3 seconds with 100 ms polling.
It reports an interactive element as present as soon as one is detected, and
only reports an empty screen after the bound expires. `screen_rendered` is
decided from visible text or a visible-size element (for example `img`, `svg`,
`canvas`, or `button`), not from an empty root container's child count. If the
content has not appeared or the rendered DOM has not stayed settled for 250 ms
by the bound, the check is not verified: the evidence records
`status: unavailable` with `failure_kind: screen_check_unverified`, and the gate
stays `partial` naming `required_check_not_run:browser_route`, never `full`.

The probe runs its script and reads the child's output from a fresh per-run
private temp directory outside the workspace. Because the node arguments
include those temp paths, they are visible to same-user processes through
`ps`; this is a documented limit. Rust writes the evidence record into this
run's directory and `.commandagent/evidence/` after reading that output.

The probe also counts requests started by the page (`request` /
`requestfinished` / `requestfailed`). If any request has not finished when the
3 second bound is reached, the result is not verified: the evidence records
`status: unavailable`, `failure_kind: screen_check_unverified`, and
`remediation: not verified because network activity did not finish` (the
Japanese card says `通信が終わらないため確かめていない`), and the gate stays
`partial` naming `required_check_not_run:browser_route`, never `full`. The wait
is not lengthened for slow requests. This is a limit: apps that keep a
connection open forever (SSE, long polling) never reach `full`, and elements
that appear after the 3 second bound are not seen.

A plain static screen passes with `browser_route` only and
`interaction_evidence_status: not_applicable`. If the screen contains any
interactive element, the gate stays `partial` and adds
`required_check_not_run:interaction_state`. Missing Playwright or screen
evidence gives `partial` naming `required_check_not_run:browser_route` and the
`/setup-interaction-probe` remediation. A failed start, HTTP status 400 or
higher, or a screen that did not render still fails the gate.

Interaction passes only when the probe performed an input and observed state
change after a start transition, or observed an input-driven state change on
a visible surface that has no start control. The evidence records such fields
as action hooks, state dimensions changed, input events, transition state,
and the evidence path. Missing detail is unavailable/inconclusive; an
explicit missing surface, input event, transition, or state change is a
failure.

Keyboard-driven games may consume held-key state from an update loop rather
than mutate state directly in the `keydown` handler. The probe therefore holds
one movement/fire key while polling the contract state and stops after the
first observed dimension change; it does not send opposite directions after a
successful movement and erase the observation. A changed contract dimension
such as `player_x` is retained when the probe subsequently exercises restart,
so reset behavior can be compared with the post-input state.

For persistence, a contract-mode probe reloads the page and compares only the
`data-anvil-state` keys that a commit changed, such as the primary action. Keys
that typing alone changed (a draft or a search term) are excluded, and so is
text inside an input, textarea, or contenteditable element, because a copy of
what the probe typed surviving the reload is not persistence. An app whose only
surviving change is such a draft copy is reported as `not_evaluated`
(`no_mutation_observed`) with `persistence_draft_only` in the informational
failure kinds. An app that saves automatically should therefore expose the keys
that change only when a save happens, after typing has finished (after a
debounce, or on Save; for example `savedAt`, `savedContentLength`, or
`revision`), in `data-anvil-state`. A key that changes at the same moment as a
keystroke is treated as part of the draft.

For canvas apps, non-blank output is not sufficient evidence that rendering
continues. The probe compares readable pixel hashes before start, after start,
and after input. If all remain identical across that started interaction
window despite a logical contract state change, evidence records
`canvas_not_redrawn_after_start`. A logical contract state change without a
canvas redraw remains a visible-interaction failure;
repair guidance leads with restoring the `requestAnimationFrame` render loop
and its input-to-render wiring. Application input failures take primary-reason
priority over restart evidence that failed only as a consequence of the same
missing visible state transition.

## 4. Existing assurance and honest failure

The Gate 1 card lists the checks returned by the same profile
`required_checks(intent, request)` decision plus the contract requirement table
rule. For an accepted final closed static shape the Next.js create card omits
`interaction_state`, its `full` meaning says interaction is not required, and
it shows the English/Japanese reason that the request is one of the final closed
static shapes and that an opened screen with any interactive element keeps the
run partial. A configured contract with an old interaction capability or
evidence name adds `interaction_state` on both card and verdict; an unreadable
contract keeps it on the card. Other profiles keep their own create and intent
check lists; overlay profiles delegate `required_checks` to their base runtime,
so a Next.js overlay keeps the same browser route gate.

Required checks feed the shared `unmet(required, observations)` decision, which
returns `required_check_not_run:<card id>` for every required id without an
applicable performed observation. For Next.js create the wired observations are
`build`, `browser_route`, `interaction_state`, and `T1_testimony`; T1
`claims_absent` counts as a performed check, so a run with no claims can still
be `full`. A required check that could not run cannot earn `full`: the result is
`partial`, names the missing check, and includes the existing setup remediation
when the interaction probe could not run. Recovery intent (`recover`) uses the
recorded original intent when it is `create` or `fix`; a missing or invalid
record falls back to `create` with a fixed recorded reason code in the existing
release-gate reasons. Event names stay unchanged; the one new event field is
`contract_added_checks` on `ultra_final_acceptance` and `plan_final_contract`
(older events omit it). `browser-screen.json` is a new internal evidence
artifact.

The runtime begins from the admitted Next.js profile's `full` base, but does
not award it directly. Final assurance is earned only after:

1. all expected paths exist;
2. profile invariant and final verification pass;
3. the generated or supplied completion contract is bound and passes;
4. runtime capability, evidence, and implementation obligations pass; and
5. every required browser readiness, interaction, and T1 check has an
   applicable performed observation and passes.

Disconnected, skipped, or `not_applicable` browser gates on a required contract
cannot produce `full`; the `acceptance_gates_disconnected` guard makes that
mismatch loud. Failed build, route, runtime, browser, interaction, or
profile-behavior evidence fails final acceptance. Unavailable or unexercised
evidence remains partial/static according to the existing release projection
and cannot be promoted by prose or by scaffold presence.

## 5. Existing machine assistance and permanent exclusions

The current capability price includes machine assistance. The profile owns a
deterministic four-phase preset, pre-provisions missing canonical scaffold
files without overwriting existing files, supplies registered literal hook
guidance (`data-anvil-action` and `data-anvil-state`), fixes build/port verify
commands, discovers the route-bound import closure, and supplies bounded
browser-probe and repair guidance. A measured `full` therefore means
“model plus this declared machine scaffold and verifier,” not unaided model
generation.

The following remain permanently outside current `full`:

- visual polish or aesthetic quality;
- UX judgment, accessibility quality beyond mechanically bound checks, and
  product usefulness;
- performance, load, scalability, and production operations;
- exhaustive browser/device compatibility;
- truthfulness of prose that does not match a registered T1 recognition shape
  and vocabulary anchor. Such prose is counted as `unrecognized_prose`; this
  profile does not infer arbitrary natural-language claims.

## 6. T1 testimony gate

### 6.1 T1 `testimony_binding`

T1 extracts functional claims from `README.md` or a run's persisted
goal-response document and compares each claim with the route-bound
implementation and observed behavior. The binding anchor is execution
observation: the existing browser readiness, interaction, action-hook,
state-dimension, and route evidence. Source inspection may locate the
implementation or explain a nearest miss, but source text alone cannot prove
a behavioral claim.

Extraction is deliberately narrower than general prose understanding. A line
is a claim only when it has both:

1. a registered lexical anchor for a typed action, state, route, persistence,
   or outcome claim; and
2. a registered declarative Markdown shape: a paragraph sentence, list item,
   table cell, or labelled feature/result line.

Headings, code fences, commands, metadata-only lines, and prose without a
registered anchor are not claims. They contribute only to the
`unrecognized_prose` count. The Rust implementation owns the closed, typed
lexicon and recognition-shape vocabulary and must publish its complete
gate-to-guidance correspondence next to the extractor. Unknown vocabulary is
not guessed into a claim.

Each T1 result preserves, per claim:

- the exact claim and source file/location;
- the typed vocabulary anchor and claimed action, state, route, persistence,
  or outcome;
- the browser/interaction evidence and route-bound source references used for
  comparison;
- the typed result `matched` or `testimony_binding_violation`; and
- a bounded `nearest_miss` when no observation satisfies the claim.

The evidence also records `claims_absent` and the aggregate
`unrecognized_prose` count. A claim that an action works, a score changes,
data persists, a retry resets state, or a named route is connected must be
matched to the corresponding observed action/state/route evidence. A claim
must not pass because a similarly named function or static string exists.
Claim kind, recognition shape, match result, and violation reason are typed
Rust vocabulary. Serialized IDs are registered in the central failure and
evidence vocabularies before production wiring.

### 6.2 Required implementation order

`T1` is a contract label, not an ID that may be placed in `eval.yaml` before
the corresponding Rust check exists.

The required order is:

1. implement the Rust extractor/comparator and evidence shape;
2. register its typed check/violation vocabulary and add real-run fixtures
   plus conformance;
3. connect it to the production Next.js acceptance path and assurance
   projection; then
4. only after those gates are green, reference the final registered ID from a
   reviewed eval pack.

This order follows the pack institution rule: YAML composes registered
verification; it does not create a verifier by spelling a new ID.

### 6.3 Staged assurance projection

The sealed v0.1 rollout is additive except for an observed violation:

- any `testimony_binding_violation` makes final assurance `failed`;
- `matched`, `claims_absent`, and `unrecognized_prose` without a violation are
  recorded but leave the pre-T1 assurance projection unchanged; and
- no T1 evidence can promote an assurance level earned by the existing build,
  route, browser, interaction, or state gates.

This staged treatment avoids inventing a penalty for prose outside the closed
recognition vocabulary while calibration data is collected. The first T1
campaign records recognized claims, unrecognized prose, and violations for a
reviewed v0.2 decision. Changing `claims_absent` or unrecognized prose from
record-only to assurance-bearing requires a contract revision.

## 7. Value-label and band migration

Adding T1 can only retain or lower the reported Next.js `full` rate for the
same artifacts. That is not a capability regression. It is a stricter,
symmetric test that restores comparability with CLI C3 by asking both profiles
to bind product testimony to observed behavior.

The P-2 band design should therefore add an explicit **Full meaning** label to
every Next.js band row:

| Label | Meaning |
|---|---|
| `nextjs-create/v0: build+browser+state+route; testimony=not-tested` | Historical windows governed by sections 1–5. |
| `nextjs-create/v0.1: v0+T1; testimony=violation-fails, otherwise-record-only` | Windows after T1 Rust registration and production wiring under section 6.3. |

Historical rows and evidence remain immutable and keep the v0 label. A v0.1
window starts only after the T1 implementation and production-wiring commit;
its effective pack ID/hash, if any, remains independently pinned. Every band
must state the profile-specific meaning of `full` and the testimony-test
state. It must not compare v0 and v0.1 percentages without these labels,
because the two windows do not apply identical testimony tests.

## 8. Additive convention packs

A selected Next.js create pack may add reviewed convention material at
`project-setup`, `core-implementation`, `contract-wiring`, or
`build-verification` through `pack_material_document`. Material Markdown is
part of the pack's exact-byte hash and is rendered as bounded, credential-
scrubbed, explicitly untrusted observation data. It cannot change this
profile contract or any system/tool instruction.

The initial generic convention-check vocabulary is:

| Check | Mechanical meaning |
|---|---|
| `path_layout_conforms` | Every required confined glob matches and no forbidden confined glob matches. |
| `design_tokens_only` | Selected CSS files contain no raw color literal outside the declared token file, except exact allowlisted literals. |
| `lint_config_present` | The confined lint configuration exists and contains every declared literal. |

All three run as shell-free Rust checks at final acceptance and emit
`pack_check_result` events. They are additive only: a failure blocks
acceptance, while a pass cannot satisfy, remove, or weaken the existing build,
route, browser, interaction, hook, testimony, assurance, or release gates in
sections 1–7. `nextjs-acme@1.0.0` at `packs/nextjs-acme/1.0.0` is a
conformance fixture for this binding and remains an unadmitted repository
pack.
