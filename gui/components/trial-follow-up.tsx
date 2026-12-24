"use client";

import type { CheckAgainResponse, FollowUpSummary } from "../lib/types";

type TrialFollowUpProps = {
  busy: boolean;
  checkingAgain: boolean;
  checkAgainResult: CheckAgainResponse | null;
  followUp: FollowUpSummary | null;
  onCheckAgain: () => void;
};

export function TrialFollowUp({
  busy,
  checkingAgain,
  checkAgainResult,
  followUp,
  onCheckAgain,
}: TrialFollowUpProps) {
  const summary: FollowUpSummary | null =
    checkAgainResult === null
      ? followUp
      : {
          state: checkAgainResult.state,
          permission: checkAgainResult.permission,
          targets: checkAgainResult.targets,
          changed_files: checkAgainResult.changed_files,
          changed_file_count: checkAgainResult.changed_file_count,
          changes: checkAgainResult.changes,
          out_of_target_files: checkAgainResult.out_of_target_files,
          out_of_target_count: checkAgainResult.out_of_target_count,
          excluded_locations: checkAgainResult.excluded_locations,
          check_results: checkAgainResult.check_results,
          stop_reason: checkAgainResult.stop_reason,
          confirmed: checkAgainResult.confirmed,
          inspection_incomplete: checkAgainResult.inspection_incomplete,
          confirmation_source: checkAgainResult.confirmation_source ?? null,
        };
  if (summary === null) return null;
  const canCheckAgain = summary.state === "verdict_pending" || summary.state === "failed";
  const changes = summary.changes.length > 0
    ? summary.changes.map((change) => (
        <li key={`${change.previous_path ?? ""}:${change.path}`}>
          {change.previous_path !== undefined && change.previous_path !== null
            ? `${change.previous_path} -> ${change.path}`
            : change.path}{" "}
          <span>({change.change})</span>
        </li>
      ))
    : summary.changed_files.map((path) => <li key={path}>{path}</li>);
  return (
    <section className="follow-up-summary" data-testid="follow-up-summary">
      <h3>追加の依頼の判定</h3>
      <dl>
        <div>
          <dt>状態</dt>
          <dd data-testid="follow-up-state">{summary.state}</dd>
        </div>
        <div>
          <dt>判定理由</dt>
          <dd data-testid="follow-up-stop-reason">{summary.stop_reason ?? "not recorded"}</dd>
        </div>
        <div>
          <dt>許可範囲</dt>
          <dd data-testid="follow-up-permission">{summary.permission}</dd>
        </div>
        <div>
          <dt>対象</dt>
          <dd data-testid="follow-up-targets">
            {summary.targets.length === 0 ? "[]" : summary.targets.join(", ")}
          </dd>
        </div>
        <div>
          <dt>確認済み</dt>
          <dd>{summary.confirmed ? "yes" : "no"}</dd>
        </div>
        <div>
          <dt>確認情報が不完全</dt>
          <dd>{summary.inspection_incomplete ? "yes" : "no"}</dd>
        </div>
        {summary.confirmation_source !== undefined && summary.confirmation_source !== null && (
          <div>
            <dt>確認の出所</dt>
            <dd data-testid="follow-up-confirmation-source">{summary.confirmation_source}</dd>
          </div>
        )}
      </dl>
      <h4>変更されたファイル（{summary.changed_file_count}）</h4>
      <ul data-testid="follow-up-changed-files">
        {changes.length === 0 ? <li>なし</li> : changes}
      </ul>
      <h4>対象外の変更（{summary.out_of_target_count}）</h4>
      <ul data-testid="follow-up-out-of-target-files">
        {summary.out_of_target_files.length === 0
          ? <li>なし</li>
          : summary.out_of_target_files.map((path) => <li key={path}>{path}</li>)}
      </ul>
      <h4>除外された場所</h4>
      <ul data-testid="follow-up-excluded-locations">
        {summary.excluded_locations.length === 0
          ? <li>なし</li>
          : summary.excluded_locations.map((path) => <li key={path}>{path}</li>)}
      </ul>
      <h4>チェック結果</h4>
      <ul data-testid="follow-up-check-results">
        {summary.check_results.length === 0
          ? <li>なし</li>
          : summary.check_results.map((check, index) => (
              <li key={`${check.id}:${index}`}>{check.id}: {check.result}</li>
            ))}
      </ul>
      {canCheckAgain && (
        <button
          className="primary-action"
          data-testid="follow-up-check-again"
          disabled={checkingAgain || busy}
          onClick={onCheckAgain}
          type="button"
        >
          もう一度確認
        </button>
      )}
    </section>
  );
}
