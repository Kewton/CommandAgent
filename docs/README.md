# Documentation Index

CommandAgent is a verifiable, sandboxed, budget-capped coding agent runtime for
local or private inference and automated pipelines. Each guarantee is
conditional where the product is: a Run reports what was actually verified as
its Verification Status, the OS sandbox applies where a backend is available and
applied (Seatbelt on macOS, Landlock on Linux kernel 5.13 or newer, `unavailable`
elsewhere), and a Spend Cap applies only when the operator declares one.

CommandAgent separates end-user guidance in [`guide/`](guide/README.md) from
contributor material in [`dev/`](dev/) and repository-level contracts kept at
stable paths. Start with the root [English](../README.md) or
[Japanese](../README.ja.md) README if you are new to the project; both describe
when to use CommandAgent and when another workflow fits better.

## Terminology crosswalk

User-facing documentation leads with standard concepts. Contract documents,
JSON fields, routes, and historical records keep the internal names below.

The four-concept model is **Approval** (Pre-flight Approval), **Stack
Template**, **Verification Status**, and **Admin Policy**. **Stack Template**
is the 4-concept name covering a **Stack Preset** (`profile`) and an optional
**Pinned Rule Pack** (`pack`).

| Internal contract term | User-facing term | Notes |
| --- | --- | --- |
| `Gate 1` | Pre-flight Approval | The confirmation card before a REPL or GUI Run; direct commands such as `--prompt` run without it. Card text and `ConfirmationIdentity` / `card_hash` keep the internal name. |
| `Trial` (GUI) / `Run` (CLI) | Run | One `commandagent` execution; its result reports what was actually verified. GUI routes stay under `/try/` and the app labels keep `トライアル`. |
| `assurance` | Verification Status / Level | Values the product prints include `static`, `partial`, `full`, and reduced or failed states such as `reduced` and `failed`; the JSON key stays `assurance`. |
| `Profile` | Stack Preset | Part of the 4-concept Stack Template; compiled profiles include `generic`, `nextjs`, `python-cli`, and `data`. |
| `Pack` | Pinned Rule Pack | Optional part of the 4-concept Stack Template; pinned by exact version and hash. |
| `operator root` | Admin Policy Directory | Part of Admin Policy. |
| `run budget` | Spend Cap | Part of Admin Policy; limits provider sends, tokens, cost, and wall time. The JSON key stays `run_budget`. |
| `profile tools` | Pinned Custom Tools | Part of Admin Policy. |
| `Gate 2` | Run monitoring | The delegated execution and file-backed monitoring period; it is not acceptance. |
| `Gate 3` | Verification result | Terminal evidence satisfied the fixed acceptance contract; read the verdict and Verification Status separately. |
| `Gate 4` | Failure and recovery | Required evidence is missing or failed; preserve evidence and choose an explicit recovery or close action. |

## Repository layout

The repository mixes product code, documentation, and maintainer-only internal
records. This table separates them so external visitors know what to read and
what they can ignore. Every directory below exists in the current tree.

| Path | Contents | Audience |
| --- | --- | --- |
| [`src/`](../src/) | Rust crate and the `commandagent` binary. | Product code |
| [`gui/`](../gui/) | Web GUI sources. | Product code |
| [`tests/`](../tests/) | Rust and Python test suites, including corpus fixtures. | Product code |
| [`packs/`](../packs/) | Pack definitions and fixtures. | Product code |
| [`intents/`](../intents/) | Intent specifications. | Product code |
| [`workflows/`](../workflows/) | Declarative workflow definitions. | Product code |
| [`examples/`](../examples/) | Runnable examples and rehearsal fixtures. | Product code |
| [`guide/`](guide/README.md) | Bilingual user guide (EN/JA). | User docs |
| [`user/`](user/) | End-user task documents. | User docs |
| [`dev/`](dev/) | Contributor contracts, guardrails, and harness documents. | Contributor docs |
| [`dev-reports/`](https://github.com/Kewton/CommandAgent/tree/b7c18fc0ca7f9f66c2d2a778a9faf29d18c4081e/dev-reports/) | Per-Issue development reports, kept as an internal read-only archive. | Internal records |
| [`workspace/`](../workspace/) | Maintainer runtime state and management records (`management/`). `workspace/tmp/` is untracked local scratch. | Internal records |

External contributors need the product code, `tests/`, `docs/guide/`,
`docs/user/`, and `docs/dev/`. They can ignore `dev-reports/` and `workspace/`:
both are internal maintainer records that remain in the tree as a read-only
archive. `workspace/tmp/` is untracked local scratch for temporary maintainer
ledgers and briefs; it is ignored by Git and not part of the archive. Read
tracked records as historical evidence, not as current instructions, and do not
treat them as a deliverable.

Maintainer policy (decision of 2026-11-30): `dev-reports/` and `workspace/`
stay in-tree as internal records that end users and most contributors need not
read. Whether to move them out of the tree is deferred; it will be decided in a
separate Issue only if the need arises. Historical evidence under
`workspace/management/runs/` and `docs/migration/` is immutable.

The end-user route is [getting started](user/getting-started-cli.md) →
[detailed tutorial](guide/en/tutorial.md) →
[CLI reference](guide/en/cli-reference.md). The bilingual
[guide index](guide/README.md) provides the matching Japanese route.

> Historical records describe the repository at the time they were written.
> They may not match the current code. In particular, recorded paths and
> implementation details are evidence, not current instructions.

Language values are **EN**, **JA**, or **Mixed**. Audience values distinguish
**End users**, **Contributors**, and **Historical records**. The mixed-language
content in `mechanism-ledger.md` and `integration-notes.md` is intentionally
left untranslated because these files are internal ledgers.

The immutable migration evidence is explicitly excluded from reorganization:
both files remain under [`migration/`](migration/) at their original tracked
paths.

## End-user guides

| File | Description | Language | Audience |
| --- | --- | --- | --- |
| [`guide/README.md`](guide/README.md) | Bilingual entry point for the user guide. | Mixed | End users |
| [`guide/model-probe.md`](guide/model-probe.md) | Bounded provider/model behavior measurement workflow. | EN | End users |
| [`guide/en/tutorial.md`](guide/en/tutorial.md) | Real-screen walkthrough: doctor, first REPL request through Gate 1–4, one GUI Run. | EN | New users |
| [`guide/en/cli-reference.md`](guide/en/cli-reference.md) | CLI flags, defaults, and conflicts. | EN | End users |
| [`guide/en/plan-yaml.md`](guide/en/plan-yaml.md) | Plan YAML editing, offline validation, next commands, and recovery diffs. | EN | End users |
| [`guide/en/configuration.md`](guide/en/configuration.md) | Configuration files, presets, and precedence. | EN | End users |
| [`guide/en/extensions.md`](guide/en/extensions.md) | Four GUI extension layers, boundaries, registration, and references. | EN | Extenders |
| [`guide/en/providers.md`](guide/en/providers.md) | Ollama, LM Studio, generic OpenAI-compatible (including OpenRouter routing), OpenAI, and Gemini setup. | EN | End users |
| [`guide/en/profile-tools.md`](guide/en/profile-tools.md) | Operator root, profile tools, run budgets, and billed-cost summary fields. | EN | End users |
| [`guide/en/operator-root-tutorial.md`](guide/en/operator-root-tutorial.md) | Two-stage extension walkthrough over the operator-root sample. | EN | End users |
| [`guide/en/slash-commands.md`](guide/en/slash-commands.md) | Interactive slash-command reference. | EN | End users |
| [`guide/en/troubleshooting.md`](guide/en/troubleshooting.md) | Startup, provider, and TUI troubleshooting. | EN | End users |
| [`guide/en/model-probe.md`](guide/en/model-probe.md) | Bounded role-specific provider/model measurement workflow. | EN | End users |
| [`guide/ja/tutorial.md`](guide/ja/tutorial.md) | 実際の画面で追うウォークスルー: doctor、最初の REPL 依頼から Gate 1〜4、GUI Run 1 本。 | JA | New users |
| [`guide/ja/cli-reference.md`](guide/ja/cli-reference.md) | CLI フラグ、既定値、排他関係。 | JA | End users |
| [`guide/ja/plan-yaml.md`](guide/ja/plan-yaml.md) | Plan YAML の編集、offline 検証、次コマンド、recovery 差分。 | JA | End users |
| [`guide/ja/configuration.md`](guide/ja/configuration.md) | 設定ファイル、preset、優先順位。 | JA | End users |
| [`guide/ja/extensions.md`](guide/ja/extensions.md) | GUI 拡張の 4 レイヤー、境界、登録導線、参照資料。 | JA | Extenders |
| [`guide/ja/providers.md`](guide/ja/providers.md) | Ollama、LM Studio、汎用 OpenAI 互換（OpenRouter の routing を含む）、OpenAI、Gemini の設定。 | JA | End users |
| [`guide/ja/profile-tools.md`](guide/ja/profile-tools.md) | operator root、profile tools、run budget、summary の請求額の欄。 | JA | End users |
| [`guide/ja/operator-root-tutorial.md`](guide/ja/operator-root-tutorial.md) | operator root の見本をたどる 2 段の拡張のウォークスルー。 | JA | End users |
| [`guide/ja/slash-commands.md`](guide/ja/slash-commands.md) | 対話型スラッシュコマンドのリファレンス。 | JA | End users |
| [`guide/ja/troubleshooting.md`](guide/ja/troubleshooting.md) | 起動、プロバイダ、TUI のトラブルシューティング。 | JA | End users |
| [`guide/ja/model-probe.md`](guide/ja/model-probe.md) | 役割別のプロバイダ／モデルを限定的に測定する手順。 | JA | End users |
| [`user/getting-started-cli.md`](user/getting-started-cli.md) | Install-to-first-loop CLI path, pack A/B, and bilingual glossary. | Mixed | New users |
| [`user/getting-started-gui.md`](user/getting-started-gui.md) | First GUI landing, readiness, and the four fixed Trial pages. | Mixed | New users |
| [`user/gui.md`](user/gui.md) | Stable compatibility index for the former monolithic GUI guide. | EN | End users |
| [`user/gui-trial.md`](user/gui-trial.md) | Four-route Gate 1–4 Trial flow, generation-bound process-group stop, reconnect, and lease recovery. | Mixed | End users |
| [`user/gui-history.md`](user/gui-history.md) | Compact Trial session summaries, active-stop boundary, refresh, detail routing, and A/B reading. | Mixed | End users |
| [`user/gui-extensions.md`](user/gui-extensions.md) | Extension catalog, bounded lifecycle, naming, and review preparation. | Mixed | Extenders |
| [`user/gui-setup.md`](user/gui-setup.md) | Setup/preflight, base paths, root separation, and proxy routing. | Mixed | Operators |
| [`user/gui-operations.md`](user/gui-operations.md) | Tokens, Origins, APIs, backups, recovery, and GUI smoke. | Mixed | Operators |
| [`user/gui-help-map.md`](user/gui-help-map.md) | One-to-one map from stable in-app help copy to guide sections. | Mixed | End users |
| [`user/headless.md`](user/headless.md) | Machine-readable terminal summaries and exit semantics. | EN | End users |
| [`user/first-loop.md`](user/first-loop.md) | Japanese four-gate and exact-pack A/B walkthrough. | JA | End users |

## Contributor documents and contracts

| File | Description | Language | Audience |
| --- | --- | --- | --- |
| [`README.md`](README.md) | This documentation map. | EN | Contributors |
| [`codex-harness.md`](codex-harness.md) | Repository-local Codex workflow and command map. | EN | Contributors |
| [`fix-intent-contract.md`](fix-intent-contract.md) | Frozen v0 fix-intent evidence and assurance contract. | JA | Contributors |
| [`investigation-intent-contract.md`](investigation-intent-contract.md) | Frozen v0 investigation-intent contract. | JA | Contributors |
| [`intent-skeleton.md`](intent-skeleton.md) | Intent adjudication design and compatibility boundaries. | JA | Contributors |
| [`cli-profile-contract.md`](cli-profile-contract.md) | Fixed Python CLI evidence and assurance contract. | Mixed | Contributors |
| [`ingest-profile-contract.md`](ingest-profile-contract.md) | Fixed ingest evidence and assurance contract. | JA | Contributors |
| [`pack-institution-contract.md`](pack-institution-contract.md) | Fixed assist/eval pack institution contract. | EN | Contributors |
| [`dev/dev-guardrails.md`](dev/dev-guardrails.md) | Source growth budgets and engineering guardrails. | EN | Contributors |
| [`dev/parallel-dev-harness.md`](dev/parallel-dev-harness.md) | Issue-driven parallel development: PM, development leader, helpers, workers, authority, and delegation rules. | EN | Contributors |
| [`dev/generality.md`](dev/generality.md) | Generality and earned-assurance policy. | Mixed | Contributors |
| [`dev/profile-manifest.md`](dev/profile-manifest.md) | Profile manifest schema and lifecycle. | EN | Contributors |
| [`dev/extension-catalog.md`](dev/extension-catalog.md) | Registered source/check, profile descriptor, guard, locator, and supply workflows. | EN | Contributors |
| [`dev/repository-validation.md`](dev/repository-validation.md) | Maintainer build, UAT, and copy-validation procedures. | EN | Contributors |
| [`dev/data-profile-contract.md`](dev/data-profile-contract.md) | Canonical frozen v0 data-profile contract; see the [English counterpart](dev/data-profile-contract.en.md). | JA | Contributors |
| [`dev/data-profile-contract.en.md`](dev/data-profile-contract.en.md) | Reference translation; the [Japanese counterpart](dev/data-profile-contract.md) remains authoritative. | EN | Contributors |

## Historical records

| File | Description | Language | Audience |
| --- | --- | --- | --- |
| [`dev/mechanism-ledger.md`](dev/mechanism-ledger.md) | Chronological implementation and decision ledger. | Mixed | Historical records |
| [`dev/integration-notes.md`](dev/integration-notes.md) | Integration findings and bounded regression notes. | Mixed | Historical records |
| [`dev/perf-notes.md`](dev/perf-notes.md) | Recorded performance investigations and results. | EN | Historical records |
| [`dev/uat-corpus.md`](dev/uat-corpus.md) | UAT corpus definitions and observed outcomes. | EN | Historical records |
| [`dev/uat/scenarios.md`](dev/uat/scenarios.md) | Historical UAT scenario prompts and procedures. | Mixed | Historical records |
| [`migration/migration-report.md`](migration/migration-report.md) | Repository migration record, retained at its immutable original path. | EN | Historical records |
| [`migration/anvil-commit-map.txt`](migration/anvil-commit-map.txt) | Frozen old-to-new commit mapping, retained at its immutable original path. | EN | Historical records |

## Supporting assets

| File | Description | Language | Audience |
| --- | --- | --- | --- |
| [`assets/ux-demo.md`](assets/ux-demo.md) | Instructions for reproducing the README terminal demo. | EN | Contributors |
| [`assets/ux-demo.tape`](assets/ux-demo.tape) | VHS source for the terminal demo. | EN | Contributors |
| [`assets/ux-demo.svg`](assets/ux-demo.svg) | Hand-authored terminal-demo artwork kept for reference; the READMEs embed the recorded GIFs under `assets/demo/` instead. | EN | End users |
| [`assets/demo/cli-demo.gif`](assets/demo/cli-demo.gif) | Recorded CLI demo embedded by the root English and Japanese READMEs. | EN | End users |
| [`assets/demo/gui-demo.gif`](assets/demo/gui-demo.gif) | Recorded GUI demo embedded by the root English and Japanese READMEs. | EN | End users |
