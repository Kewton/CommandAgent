"use client";

import Link from "next/link";
import { useEffect, useRef, useState } from "react";

import type { TrialRunState } from "../hooks/use-trial-run";
import { trialRoutePath } from "../lib/base-path";
import { byteLabel, trialGateLabel, trialStatusLabel } from "../lib/format";
import type {
  BoundedText,
  FailureDiagnostics,
  FailureExplanation,
  PolledSession,
} from "../lib/types";
import { DocumentViewer } from "./document-viewer";
import { TrialFailureExplanation } from "./trial-failure-explanation";
import { TrialFollowUp } from "./trial-follow-up";
import { TrialPhaseTiming } from "./trial-phase-timing";
import { TrialRunIdentity } from "./trial-run-identity";
import { TrialTaskProgress } from "./trial-task-progress";
import {
  hasFailureDiagnostics,
  hasVerificationResults,
  TrialFailureDiagnostics,
} from "./trial-failure-diagnostics";

export function TrialTerminal({ run }: { run: TrialRunState }) {
  const {
    artifacts, busy, checkAgainResult, checkingAgain, confirmDirective, confirmRecoveryRun,
    created, directive, directivePermission, directiveTargets, directiveText,
    evidenceAnnouncement, evidenceDocument, evidenceError, evidenceLoading, evidenceOpen,
    persistDirective, persistDirectiveSelection, proposeRecoveryRun, readArtifact, readEvents,
    readRecoveryDocument, recoveryRun, recoveryRunAcknowledged, runCheckAgain, selectDirectivePermission,
    session, setDirective, setDirectivePermission, setDirectiveTargets, setDirectiveText,
    setRecoveryRunAcknowledged, setStage, stage, startNewRun, terminalRef,
  } = run;
  const evidenceViewerRef = useRef<HTMLDivElement>(null);
  const [targetDraft, setTargetDraft] = useState("");
  const displayedFailureExplanation = session === null
    ? null
    : visibleFailureExplanation(session);
  const previousRunNotice = session?.recovery_plan?.previous_run_notice ?? null;
  const selectionPending =
    directive !== null && directive.selection_required === true && directive.directive_hash === null;
  const selectionReady =
    directivePermission === "any_file" ||
    (directivePermission === "only_these_files" &&
      directiveTargets.length > 0 &&
      targetDraft.trim() === "");
  const receiptConfirmReady =
    directive !== null &&
    directive.directive_hash !== null &&
    (directive.issued_gate === "gate_4" ||
      directive.permission === "any_file" ||
      (directive.permission === "only_these_files" &&
        (directive.targets?.length ?? 0) > 0));

  function updateTargets(update: (current: string[]) => string[]) {
    setDirectiveTargets(update);
  }

  useEffect(() => {
    if (evidenceDocument === null || evidenceLoading) return;
    const frame = window.requestAnimationFrame(() => {
      const target = evidenceViewerRef.current;
      if (target === null) return;
      target.focus({ preventScroll: true });
      target.scrollIntoView({ behavior: "smooth", block: "start" });
    });
    return () => window.cancelAnimationFrame(frame);
  }, [evidenceDocument, evidenceLoading]);

  return (
    <>
      {stage === "terminal" && session !== null && (
        <section
          className="terminal-grid"
          data-testid="terminal-gate"
          ref={terminalRef}
          tabIndex={-1}
        >
          <article className="panel verdict-card" data-status={session.status}>
            <span className="panel-index">
              実行結果 / {session.gate === "gate_3" ? "Gate 3" : "Gate 4"}
            </span>
            <h2 data-testid="terminal-result-heading">{terminalHeading(session)}</h2>
            <p className="terminal-gate-explanation">{gateExplanation(session.gate)}</p>
            <dl className="terminal-result-summary" data-testid="terminal-result-summary">
              <div>
                <dt>結果</dt>
                <dd data-testid="terminal-verdict-summary">{resultSummary(session)}</dd>
              </div>
              <div>
                <dt>{session.gate === "gate_3" ? "判定理由" : "原因"}</dt>
                <dd data-testid="terminal-assurance-summary">{reasonSummary(session)}</dd>
              </div>
              <div>
                <dt>次の一手</dt>
                <dd data-testid="terminal-status-summary">{nextActionSummary(session)}</dd>
              </div>
            </dl>
            <TrialFollowUp
              busy={busy}
              checkAgainResult={checkAgainResult}
              checkingAgain={checkingAgain}
              followUp={session.follow_up ?? null}
              onCheckAgain={() => void runCheckAgain()}
            />
            {session.gate === "gate_4" && displayedFailureExplanation !== null && (
              <TrialFailureExplanation
                busy={busy}
                evidenceLoading={evidenceLoading}
                explanation={displayedFailureExplanation}
                onConfirmRecoveryRun={confirmRecoveryRun}
                onApplyToContinuation={(value) => {
                  setDirectiveText(value);
                  setDirective(null);
                }}
                onOpenArtifact={readArtifact}
                onOpenEvents={readEvents}
                onOpenRecoveryDocument={readRecoveryDocument}
                onProposeRecoveryRun={proposeRecoveryRun}
                recoveryRun={recoveryRun}
                recoveryRunAcknowledged={recoveryRunAcknowledged}
                runnable={session.recovery_plan?.runnable ?? true}
                setRecoveryRunAcknowledged={setRecoveryRunAcknowledged}
              />
            )}
            {session.gate === "gate_4" && displayedFailureExplanation !== null &&
              previousRunNotice !== null && (
                <div
                  className="source-note recovery-plan-previous-run"
                  data-testid="recovery-plan-previous-run"
                >
                  <p>{previousRunNotice.ja}</p>
                  <p lang="en">{previousRunNotice.en}</p>
                </div>
              )}
            {(session.gate === "gate_4" && displayedFailureExplanation == null &&
              (session.status === "failed" ||
              hasFailureDiagnostics(session.failure_diagnostics, session.stop_reason))) && (
              <TrialFailureDiagnostics
                diagnostics={session.failure_diagnostics}
                fallbackStopReason={session.stop_reason}
                testId="terminal-failure-diagnostics"
              />
            )}
            {session.gate === "gate_3" &&
              hasVerificationResults(session.failure_diagnostics) && (
                <TrialFailureDiagnostics
                  diagnostics={session.failure_diagnostics}
                  mode="verification"
                  testId="terminal-verification-results"
                />
            )}
            <TrialRunIdentity
              identity={session.identity}
              manualRecovery={session.recovery_manual_run}
              recovery={session.recovery_auto_run}
            />
            <TrialPhaseTiming
              phases={session.phases}
              totalProcessingDurationMs={session.total_processing_duration_ms ?? null}
              wallDurationMs={session.wall_duration_ms ?? null}
            />
            <TrialTaskProgress
              evidenceLoading={evidenceLoading}
              onOpenEvents={readEvents}
              progress={session.task_progress}
              terminal
            />
            <Link
              className="terminal-history-link"
              data-testid="terminal-session-history-link"
              href={`${trialRoutePath("history")}#trial-session-${session.id}`}
            >
              このセッションをトライアル実行履歴で確認
            </Link>
            <details className="acceptance-sheet-details" data-testid="terminal-acceptance-details">
              <summary>受入シートの詳細を表示</summary>
              <pre>
                {session.acceptance_sheet ?? "実行結果の証跡が不足しているため、受入シートは生成されていません。"}
              </pre>
            </details>
          </article>
          <aside className="panel next-action-card">
            <span className="panel-index">任意の次の操作</span>
            <h2>追加の依頼を入力</h2>
            <p>保存前に認証情報を除去し、実行前に内容をもう一度確認します。確定済みの必須チェックは変更できません。</p>
            <label htmlFor="directive-input">追加の依頼</label>
            <textarea
              data-testid="directive-input"
              id="directive-input"
              onChange={(event) => {
                setDirectiveText(event.target.value);
                setDirective(null);
                setDirectivePermission(null);
                setDirectiveTargets([]);
                setTargetDraft("");
              }}
              placeholder="実行結果を踏まえた追加の依頼を入力…"
              rows={4}
              value={directiveText}
            />
            <button
              className="secondary-action"
              disabled={busy || directive !== null || directiveText.trim() === ""}
              onClick={() => void persistDirective()}
              type="button"
            >
              追加の依頼を確認用に準備
            </button>
            {directive !== null && selectionPending && (
              <div className="directive-selection" data-testid="directive-permission-options">
                <strong>{directive.scrubbed_directive}</strong>
                <p>
                  変更を許可する範囲を選んでください。選択するまで確定できません。
                </p>
                <div aria-label="変更を許可する範囲" role="group">
                  <button
                    aria-pressed={directivePermission === "only_these_files"}
                    className={directivePermission === "only_these_files" ? "primary-action" : "secondary-action"}
                    data-testid="directive-permission-only-these-files"
                    disabled={busy}
                    onClick={() => void selectDirectivePermission("only_these_files")}
                    type="button"
                  >
                    指定したファイルだけ変更を許可
                  </button>
                  <button
                    aria-pressed={directivePermission === "any_file"}
                    className={directivePermission === "any_file" ? "primary-action" : "secondary-action"}
                    data-testid="directive-permission-any-file"
                    disabled={busy}
                    onClick={() => void selectDirectivePermission("any_file")}
                    type="button"
                  >
                    作業フォルダー内の任意のファイル変更を許可
                  </button>
                </div>
                {(directive.suggested_targets?.length ?? 0) > 0 && (
                  <fieldset data-testid="directive-suggested-targets">
                    <legend>依頼文で見つかった既存ファイル（候補）</legend>
                    {(directive.suggested_targets ?? []).map((path) => (
                      <label key={path}>
                        <input
                          checked={directiveTargets.includes(path)}
                          data-testid="directive-suggested-target"
                          onChange={(event) => {
                            updateTargets((current) => event.target.checked
                              ? (current.includes(path) ? current : [...current, path])
                              : current.filter((value) => value !== path));
                          }}
                          type="checkbox"
                        />
                        <span>{path}</span>
                      </label>
                    ))}
                  </fieldset>
                )}
                {directivePermission === "any_file" && (
                  <p data-testid="directive-any-file-note">
                    作業フォルダー内の任意のファイルが対象です（対象: []）。
                  </p>
                )}
                {directivePermission === "only_these_files" && (
                  <div className="directive-targets" data-testid="directive-targets">
                    <ul>
                      {directiveTargets.map((path) => (
                        <li key={path}>
                          <span>{path}</span>
                          <button
                            aria-label={`${path} を対象から外す`}
                            disabled={busy}
                            onClick={() => updateTargets((current) => current.filter((value) => value !== path))}
                            type="button"
                          >
                            削除
                          </button>
                        </li>
                      ))}
                    </ul>
                    <label htmlFor="directive-target-input">対象ファイルを追加</label>
                    <input
                      data-testid="directive-target-input"
                      id="directive-target-input"
                      onChange={(event) => setTargetDraft(event.target.value)}
                      placeholder="src/app/page.tsx"
                      type="text"
                      value={targetDraft}
                    />
                    <button
                      className="secondary-action"
                      data-testid="directive-target-add"
                      disabled={busy || targetDraft.trim() === ""}
                      onClick={() => {
                        const value = targetDraft.trim();
                        if (value !== "") {
                          updateTargets((current) => current.includes(value) ? current : [...current, value]);
                        }
                        setTargetDraft("");
                      }}
                      type="button"
                    >
                      対象に追加
                    </button>
                  </div>
                )}
                <button
                  className="primary-action"
                  data-testid="directive-selection-prepare"
                  disabled={busy || directivePermission === null || !selectionReady}
                  onClick={() => void persistDirectiveSelection()}
                  type="button"
                >
                  選択内容で確認用に準備
                </button>
              </div>
            )}
            {directive !== null && directive.directive_hash !== null && (
              <div className="directive-receipt" data-testid="directive-receipt">
                <strong>{directive.scrubbed_directive}</strong>
                <code>{directive.directive_hash}</code>
                <small>{trialGateLabel(directive.issued_gate)} · 追加依頼 {directive.directive_round}</small>
                {directive.permission !== undefined && directive.permission !== null && (
                  <small data-testid="directive-receipt-permission">許可範囲: {directive.permission}</small>
                )}
                {directive.permission === "only_these_files" && (
                  <small data-testid="directive-receipt-targets">
                    対象: {(directive.targets ?? []).join(", ")}
                  </small>
                )}
                <button
                  className="primary-action"
                  disabled={busy || !receiptConfirmReady}
                  onClick={() => void confirmDirective()}
                  type="button"
                >
                  確認して追加の依頼を実行
                </button>
              </div>
            )}
            <button
              className="close-action"
              data-testid="close-session"
              onClick={() => setStage("closed")}
              type="button"
            >
              追加実行せず終了
            </button>
          </aside>
        </section>
      )}

      {evidenceOpen && created !== null && (stage === "gate_2" || stage === "terminal") && (
        <section className="panel session-files-panel" data-testid="trial-session-files">
          <header className="panel-heading">
            <div>
              <span className="panel-index">読み取り専用セッションファイル</span>
              <h2>セッションファイル</h2>
            </div>
            <span>{evidenceLoading ? "読み込み中…" : `${artifacts.length} 件`}</span>
          </header>
          {evidenceError !== null && <p className="trial-error" role="alert">{evidenceError}</p>}
          <div className="session-files-workbench">
            <aside className="session-file-list" aria-label="セッションファイル">
              <button
                className={evidenceDocument?.path === "events.jsonl" ? "active" : ""}
                data-testid="trial-events-open"
                disabled={evidenceLoading}
                onClick={() => void readEvents()}
                type="button"
              >
                <span>events.jsonl</span>
                <small>直近 200 行</small>
              </button>
              {artifacts.filter((artifact) => artifact.path !== "events.jsonl").map((artifact) => (
                <button
                  className={evidenceDocument?.path === artifact.path ? "active" : ""}
                  data-testid={artifact.path === "summary.md" ? "trial-summary-open" : undefined}
                  disabled={evidenceLoading}
                  key={artifact.path}
                  onClick={() => void readArtifact(artifact.path)}
                  type="button"
                >
                  <span>{artifact.id}</span>
                  <small>{byteLabel(artifact.size_bytes)}</small>
                </button>
              ))}
            </aside>
            <div
              aria-label={evidenceDocument === null
                ? "セッション文書ビューアー"
                : `${evidenceDocument.id} 文書ビューアー`}
              className="session-file-document"
              data-testid="trial-file-viewer"
              ref={evidenceViewerRef}
              role="region"
              tabIndex={-1}
            >
              <p
                aria-atomic="true"
                aria-live="polite"
                className="trial-copy-announcement"
                data-testid="trial-document-open-announcement"
                role="status"
              >
                {evidenceAnnouncement ?? ""}
              </p>
              <DocumentViewer
                document={evidenceDocument}
                empty="イベント、サマリー、または受入成果物を選択すると、ここに表示します。"
              />
            </div>
          </div>
        </section>
      )}

      {stage === "closed" && (
        <section className="panel closed-card" data-testid="closed-session" tabIndex={-1}>
          <span>セッション終了</span>
          <h2>追加の操作は実行されていません。</h2>
          <button
            className="primary-action"
            data-testid="start-new-run"
            onClick={startNewRun}
            type="button"
          >
            新しい実行を開始
          </button>
        </section>
      )}
    </>
  );
}

function visibleFailureExplanation(session: PolledSession): FailureExplanation | null {
  const explanation = session.failure_explanation ?? null;
  const recoveryPlan = session.recovery_plan;
  if (explanation === null) {
    if (recoveryPlan === undefined || !recoveryPlan.runnable || recoveryPlan.path === null) {
      return null;
    }
    return recoveryOnlyFailureExplanation(session, recoveryPlan.path);
  }
  if (recoveryPlan === undefined) return explanation;
  return {
    ...explanation,
    recovery: {
      ...explanation.recovery,
      recovery_plan_path: recoveryPlan.path ?? explanation.recovery.recovery_plan_path,
    },
  };
}

function recoveryOnlyFailureExplanation(
  session: PolledSession,
  path: BoundedText,
): FailureExplanation {
  const emptyList = { items: [], total_count: 0, truncated: false };
  const totalPhases = Math.max(0, ...session.phases.map((phase) => phase.total));
  return {
    projection_status: "fallback",
    category: session.status === "interrupted" ? "interrupted" : "unknown",
    location: {
      interval_index: 1,
      plan_execution_id: null,
      phase: null,
      step: null,
    },
    primary: {
      summary: {
        value: session.stop_reason ?? "現在の実行区間は中断されました。",
        truncated: false,
      },
      failure_kind: null,
      reason_code: null,
    },
    evidence: {
      command: null,
      exit_code: null,
      stdout: null,
      stderr: null,
      verification_status: null,
      acceptance_status: null,
      release_gate_status: null,
      observations: [],
      observation_count: 0,
      observations_truncated: false,
      missing_paths: emptyList,
      changed_paths: emptyList,
      evidence_paths: emptyList,
    },
    progress: {
      completed_phases: session.phases.length,
      total_phases: totalPhases,
      completed_tasks: 0,
      total_tasks: 0,
      repair_attempts: 0,
      workspace_state: "unknown",
      partial_artifact_state: "unknown",
    },
    recovery: {
      next_action_code: null,
      explanation: {
        value: "Review the recorded execution and the runnable Recovery Plan.",
        truncated: false,
      },
      viable_actions: emptyList,
      repair_prompt_path: null,
      recovery_plan_path: path,
      suggested_command: null,
      suggested_yaml_command: null,
      continuation_eligible: false,
      continuation_reason: { value: "no_structured_recovery", truncated: false },
      resolution: {
        control_final_acceptance_status: null,
        treatment_final_acceptance_status: null,
        treatment_promotion_status: "not_attempted",
        treatment_rejection_reason: null,
        control_retained: false,
        effective_artifact_source: "control",
      },
    },
    technical: { machine_codes: emptyList },
  };
}

export function terminalHeading(session: PolledSession): string {
  return session.gate === "gate_3"
    ? "すべての必須チェックに合格しました"
    : "実行結果と次の一手を確認してください";
}

function gateExplanation(gate: string): string {
  return gate === "gate_3"
    ? "Gate 3 は、固定された必須チェックをすべて満たした実行結果です。"
    : "Gate 4 は、未達または不十分な必須チェックがあり、証跡と次の操作を確認する結果です。";
}

function resultSummary(session: PolledSession): string {
  return `${statusSummary(session.status)} ${verdictSummary(session.verdict)}`;
}

function verdictSummary(verdict: string | null): string {
  if (verdict === null) return "最終受け入れは記録されていません。";
  if (["static", "partial", "none", "reduced"].includes(verdict)) {
    return "最終受け入れは記録されていません。";
  }
  return ["pass", "passed", "full", "full_success", "completed"].includes(verdict)
    ? "最終受け入れは合格として記録されています。"
    : "最終受け入れは不合格として記録されています。";
}

function reasonSummary(session: PolledSession): string {
  const unverifiedReadme = unverifiedReadmeLine(session);
  if (session.gate === "gate_3") {
    const base = "独立検証を含む必須チェックがすべて合格しました。";
    return unverifiedReadme === null ? base : `${base} ${unverifiedReadme}`;
  }
  const assurance = assuranceSummary(session.assurance);
  const probeFailure = failedProfileBehaviorProbe(session.failure_diagnostics);
  const probePartial = partialProfileBehaviorProbe(session.failure_diagnostics);
  const translatedReason = translateAssuranceReason(session.assurance_reason);
  const assuranceReason =
    probeFailure !== null
      ? session.assurance_reason === "cli_probe_not_run" ||
        session.assurance_reason === null ||
        session.assurance_reason.trim() === "" ||
        translatedReason === null
        ? profileBehaviorProbeFailureReason(probeFailure)
        : `${profileBehaviorProbeFailureReason(probeFailure)} ${translatedReason}`
      : probePartial !== null
        ? [translatedReason, profileBehaviorProbeRecordedReason(probePartial)]
            .filter((reason): reason is string => reason !== null && reason.trim() !== "")
            .join(" ")
        : translatedReason;
  const stopReason = translateStopReason(session.stop_reason);
  const base =
    stopReason !== null && assuranceReason !== null
      ? `${stopReason} ${assurance} ${assuranceReason}`
      : stopReason !== null
        ? `${stopReason} ${assurance}`
        : assuranceReason !== null
          ? `${assurance} ${assuranceReason}`
          : `${assurance} 原因は記録されていません。`;
  return unverifiedReadme === null ? base : `${base} ${unverifiedReadme}`;
}

function unverifiedReadmeLine(session: PolledSession): string | null {
  const reason = (session.failure_diagnostics?.probe_findings ?? [])
    .flatMap((finding) => finding.reasons)
    .map((value) => value.trim())
    .find((value) => value.startsWith("README lines not verified:"));
  if (reason === undefined) return null;
  const match = /^README lines not verified: (\d+) \(first 3: (.*)\)$/.exec(reason);
  if (match === null) return reason;
  return `README のうち、確かめていない行：${match[1]} 行（先頭 3 件：${match[2]}）`;
}

type ProbeFinding = FailureDiagnostics["probe_findings"][number];

function failedProfileBehaviorProbe(
  diagnostics: FailureDiagnostics | null | undefined,
): ProbeFinding | null {
  return diagnostics?.probe_findings.find(
    (finding) => finding.name === "profile_behavior_probe" && isFailedProbeStatus(finding.status),
  ) ?? null;
}

function partialProfileBehaviorProbe(
  diagnostics: FailureDiagnostics | null | undefined,
): ProbeFinding | null {
  return diagnostics?.probe_findings.find(
    (finding) =>
      finding.name === "profile_behavior_probe" &&
      ["partial", "static"].includes((finding.status ?? "").trim().toLowerCase()) &&
      finding.reasons.length > 0,
  ) ?? null;
}

function isFailedProbeStatus(status: string | null): boolean {
  return status !== null && status.trim().toLowerCase() === "failed";
}

function profileBehaviorProbeRecordedReason(finding: ProbeFinding): string {
  const reasons = finding.reasons
    .map((reason) => translateProbeReason(reason.trim()))
    .filter((reason) => reason !== "");
  const why = reasons.length > 0 ? reasons.join(" / ") : "理由は記録されていません";
  return `動作プローブの記録: ${why}`;
}


function translateProbeReason(reason: string): string {
  if (reason === "") return reason;
  if (reason.startsWith("README lines not verified:")) return "";
  if (reason.startsWith("required_check_not_run:")) {
    return `必須チェック ${reason.slice("required_check_not_run:".length)} が未実行または未検証です。README の出力例は新しい run で修正してください（同じ run 内の編集は cli_case_binding_changed で失敗します）。`;
  }
  if (reason.startsWith("unverified examples:")) {
    return `${reason}（未検証の使用例があります。README の出力例は新しい run で修正してください。同じ run 内の編集は cli_case_binding_changed で失敗します）`;
  }
  if (reason.startsWith("unverified line:")) {
    return `${reason}（確かめていない行）`;
  }
  if (reason.startsWith("read as a command:")) {
    return `${reason}（コマンドとして読んだ行があります。README の出力例は新しい run で修正してください。同じ run 内の編集は cli_case_binding_changed で失敗します）`;
  }
  if (reason.includes(" fence did not match; write the output under the usage example, or put unrelated fences before the usage example")) {
    return `${reason}（このフェンスは使用例の出力と一致しません。使用例の直下に出力を書くか、無関係なフェンスを使用例より前に置くと full にできます。README の修正は新しい run で行ってください。同じ run 内の編集は cli_case_binding_changed で失敗します）`;
  }
  if (reason.includes(" cannot be read; ")) {
    return `${reason}（この README 行は読み取れません。理由を確認し、実行コマンドを \`$ \` 付きの独立したフェンスに書くなどして新しい run で直してください）`;
  }
  if (reason.startsWith("lines read as headings:")) {
    return `${reason}（見出しとして読んだ行があります）`;
  }
  if (reason.startsWith("cli_case_binding_changed:")) {
    return `${reason}（同一実行内では README の出力例を修正できません。新しい run を開始してください）`;
  }
  if (reason.startsWith("failing line ")) {
    return `${reason}（失敗した行を確認し、新しい run で修正してください）`;
  }
  return reason;
}

function profileBehaviorProbeFailureReason(finding: ProbeFinding): string {
  const reasons = finding.reasons
    .map((reason) => translateProbeReason(reason.trim()))
    .filter((reason) => reason !== "");
  const why = reasons.length > 0 ? reasons.join(" / ") : "理由は記録されていません";
  const evidence = finding.evidence_path?.trim();
  return `独立した動作プローブは実行され、失敗しました。理由: ${why}${evidence ? `（証跡: ${evidence}）` : ""}`;
}

function assuranceSummary(assurance: string | null): string {
  switch (assurance) {
    case "full": return "必要な実行証跡がすべて記録されています。";
    case "partial": return "必要な実行証跡の一部だけが記録されています。";
    case "static": return "実行検証は完了しておらず、静的な証跡だけが記録されています。";
    case "failed": return "記録された証跡に、必須チェックの不合格があります。";
    case null: return "保証水準は記録されていません。";
    default: return "詳しい保証水準は下の受入シートで確認してください。";
  }
}

function translateAssuranceReason(reason: string | null | undefined): string | null {
  if (reason === null || reason === undefined || reason.trim() === "") return null;
  switch (reason) {
    case "cli_probe_not_run":
      return "独立した CLI 動作プローブは実行されていません。";
    case "data_profile_probe_not_run":
      return "独立したデータ動作プローブは実行されていません。";
    case "investigation_probe_not_run":
      return "独立した調査プローブは実行されていません。";
    case "profile_not_admitted":
      return "未承認プロファイルのため、保証上限は static です。";
    case "acceptance_not_full_success":
      return "最終受け入れが full success に到達していません。";
    case "generic profile — no capability contract, no behavioral verification":
      return "汎用プロファイルには能力契約と動作検証がありません。";
    default:
      if (reason.startsWith("required_check_not_run:")) {
        return `必須チェック ${reason.slice("required_check_not_run:".length)} が未実行または未検証です。README の出力例は新しい run で修正してください（同じ run 内の編集は cli_case_binding_changed で失敗します）。`;
      }
      if (reason.startsWith("unverified examples:") || reason.startsWith("unverified line:") || reason.startsWith("read as a command:") || reason.startsWith("lines read as headings:") || reason.startsWith("cli_case_binding_changed:") || reason.startsWith("failing line ") || reason.includes(" cannot be read; ") || reason.includes(" fence did not match; ")) {
        return translateProbeReason(reason);
      }
      if (reason.startsWith("missing_required_evidence:")) {
        return `必須証跡が不足しています（${reason.slice("missing_required_evidence:".length)}）。`;
      }
      return `記録された保証理由: ${reason}`;
  }
}

function translateStopReason(reason: string | null | undefined): string | null {
  if (reason === null || reason === undefined || reason.trim() === "" || reason === "completed") {
    return null;
  }
  if (reason === "interrupted by user") return "ユーザー操作により中断されました。";
  if (reason.includes("did not record a completion contract path")) {
    return "完了の契約記録がないため確認できません。新しい Trial を始めてください。";
  }
  return `記録された停止理由: ${reason.split("\n", 1)[0]}`;
}

function nextActionSummary(session: PolledSession): string {
  const action = session.next_action?.trim();
  if (action === undefined || action === "" || action === "none") {
    return session.gate === "gate_3"
      ? "追加操作はありません。"
      : "次の一手は記録されていません。";
  }
  switch (action) {
    case "fix_command_failure": return "コマンドの失敗を修正してから再実行します。";
    case "repair_release_gate_failure": return "リリースゲートの不合格を修正して再検証します。";
    case "resume_or_rerun_command": return "コマンドを再開または再実行します。";
    case "run_acceptance_or_review_changes":
      return "受入検査を実行するか、変更内容とテスト結果を確認します。";
    case "inspect_summary_and_resume_or_rerun":
      return "summary.md を確認してから再開または再実行します。";
    case "run_setup_interaction_probe_to_enable_interaction_release_checks":
      return "interaction probe を準備して再検証します。";
    case "elevated_model": return "より高性能なモデルを選び、Gate 1 から再確認します。";
    default: return `記録された次の一手: ${action}`;
  }
}

function statusSummary(status: string): string {
  switch (status) {
    case "completed": return "実行は完了しました。";
    case "failed": return "実行は失敗として終了しました。";
    case "interrupted": return "実行は中断されました。";
    case "starting": return "実行を開始しています。";
    case "running": return "実行中です。";
    case "verdict_pending": return `${trialStatusLabel(status)}です。`;
    default: return "詳しい状態は下の受入シートで確認してください。";
  }
}
