"use client";

import { useEffect, useState } from "react";

import type { TrialRunState } from "../hooks/use-trial-run";
import { unsupportedPairGuidance } from "../hooks/use-trial-compose";
import { apiPath } from "../lib/base-path";
import type { OllamaThink, TrialIntent, TrialWorkspaceLease } from "../lib/types";
import { useShellRuntimeStatus } from "./shell";

const localModelProviders = new Set(["ollama", "lm-studio"]);
const OPENAI_COMPATIBLE_PROVIDER = "openai-compatible";
const OPENAI_COMPATIBLE_LABEL = "OpenAI-compatible (vLLM / CommandInfer)";
export const OPENAI_COMPATIBLE_DISABLED_MESSAGE =
  "OpenAI-compatible (vLLM / CommandInfer) はサーバーで --openai-compatible-base-url を設定するまで選択できません。";

export function TrialCompose({ run }: { run: TrialRunState }) {
  const {
    busy, checkContract, compatiblePacks, composeRef, created, error, errorReconnectSessionId,
    inspectWorkspaceLease, launchIdentityLocked, optionsError, reconnectExisting,
    launchBlockReason, reconnectSessionId, selectedPack, selectedProfile, selectedProvider,
    setConfirmed, setProposal, setProviderChanged, setReconnectSessionId, setStage,
    setWorkspaceLease, spec,
    trialAccessReady, trialOptions, trialToken, trialTokenAuthEnabled, update, updateTrialToken,
    workspaceLease,
  } = run;
  const runtime = useShellRuntimeStatus();
  const openaiCompatibleConfigured = runtime?.data?.openai_compatible_configured === true;
  const executorProviderModels = useProviderModels(spec.provider);
  const plannerProviderModels = useProviderModels(spec.planner_provider);
  const [requestedPack, setRequestedPack] = useState<string | null>(null);
  const executorModelUnknown = unknownDiscoveredModel(spec.model, executorProviderModels);
  const plannerModelUnknown = unknownDiscoveredModel(spec.planner_model, plannerProviderModels);
  const ollamaRoleSelected = spec.provider === "ollama" || spec.planner_provider === "ollama";
  const packPreselectionWarning =
    requestedPack !== null && trialOptions !== null && spec.pack !== requestedPack;
  const pairGuidance = unsupportedPairGuidance(trialOptions, spec.profile, spec.intent);

  useEffect(() => {
    setRequestedPack(new URLSearchParams(window.location.search).get("pack"));
  }, []);

  return (
    <div className="trial-compose panel" ref={composeRef} tabIndex={-1}>
      <header className="panel-heading">
        <div>
          <span className="panel-index">GATE 1 / 実行前確認</span>
          <h2>実行内容を確認</h2>
        </div>
        <span className="gate-chip">下書き</span>
      </header>
      <div className="gate-one-primer" data-testid="gate-one-primer">
        <strong>Gate 1 は CLI 実行前の確認です</strong>
        <p>
          目標、正確なモデル ID、変更範囲、検証条件をカードで確認します。
          サンプルも自動実行されず、確認チェックを入れるまで CLI は起動しません。
        </p>
      </div>
      {launchBlockReason !== null &&
        workspaceLease !== null &&
        workspaceLease.status !== "idle" && (
        <div className="lease-inline-notice" data-testid="lease-inline-notice" role="status">
          <p>{launchBlockReason}</p>
          <button
            className="inline-action"
            disabled={busy || !trialAccessReady}
            onClick={() => void reconnectExisting(workspaceLease.session_id)}
            type="button"
          >
            セッション {workspaceLease.session_id} に再接続
          </button>
        </div>
      )}
      {trialTokenAuthEnabled ? (
        <>
          <label htmlFor="trial-token">トライアルアクセストークン</label>
          <input
            autoComplete="off"
            autoCapitalize="none"
            data-testid="trial-token"
            disabled={launchIdentityLocked}
            id="trial-token"
            onChange={(event) => {
              updateTrialToken(event.target.value);
              setWorkspaceLease(null);
              if (created === null) {
                setProposal(null);
                setConfirmed(false);
                setStage("compose");
              }
            }}
            spellCheck={false}
            type="password"
            value={trialToken}
          />
        </>
      ) : (
        <p className="source-note" data-testid="trial-token-auth-disabled">
          トライアルトークン認証はサーバー設定で無効です。
        </p>
      )}
      <label htmlFor="trial-goal">目標</label>
      <textarea
        data-testid="trial-goal"
        disabled={launchIdentityLocked}
        id="trial-goal"
        onChange={(event) => update("goal", event.target.value)}
        rows={5}
        value={spec.goal}
      />
      <label htmlFor="trial-working-directory">作業ディレクトリ</label>
      <input
        autoCapitalize="none"
        autoComplete="off"
        data-testid="trial-working-directory"
        disabled={launchIdentityLocked}
        id="trial-working-directory"
        onChange={(event) => update("working_directory", event.target.value)}
        placeholder="未指定: sessions/&lt;session-id&gt;"
        spellCheck={false}
        value={spec.working_directory}
      />
      <small className="trial-field-hint" data-testid="trial-working-directory-hint">
        --execution-root 配下の既存ディレクトリを相対パスで指定します。未指定ならセッション専用ディレクトリを作成します。
      </small>
      <div className="trial-fields">
        <label>
          Recovery Plan 自動実行回数
          <input
            data-testid="trial-recovery-plan-auto-runs"
            disabled={launchIdentityLocked}
            max={20}
            min={0}
            onChange={(event) => update("recovery_plan_auto_runs", Number(event.target.value))}
            step={1}
            type="number"
            value={spec.recovery_plan_auto_runs}
          />
          <small className="trial-field-hint">0〜20 回。初回実行はこの回数に含みません。</small>
        </label>
        <label>
          プロファイル
          <select
            data-testid="trial-profile"
            disabled={launchIdentityLocked || trialOptions === null}
            value={spec.profile}
            onChange={(event) => {
              setRequestedPack(null);
              update("profile", event.target.value);
            }}
          >
            {trialOptions === null ? (
              <option value={spec.profile}>許可済みプロファイルを読み込み中…</option>
            ) : (
              trialOptions.profiles.map((option) => (
                <option key={option.id} value={option.id}>{option.label}</option>
              ))
            )}
          </select>
          {selectedProfile !== undefined && (
            <small className="trial-field-hint" data-testid="trial-profile-description">
              {selectedProfile.description}
              {selectedProfile.status === "draft" && (
                <> manifest: {selectedProfile.manifest_hash} · 未承認 · 保証上限 static</>
              )}
            </small>
          )}
        </label>
        <label>
          実行目的
          <select
            data-testid="trial-intent"
            disabled={launchIdentityLocked}
            value={spec.intent ?? ""}
            onChange={(event) => {
              setRequestedPack(null);
              update("intent", (event.target.value || null) as TrialIntent | null);
            }}
          >
            <option value="">自動判定</option>
            <option value="create">作成</option>
            <option value="fix">修正</option>
            <option value="investigate">調査</option>
          </select>
          <small className="trial-field-hint">
            自動判定は依頼文から推論します。明示した目的は Gate 1 で固定されます。
          </small>
          {pairGuidance !== null && (
            <small className="trial-model-warning" data-testid="trial-pair-guidance" role="status">
              {pairGuidance}
            </small>
          )}
        </label>
        <label>
          検証パック
          <select
            data-testid="trial-pack"
            disabled={launchIdentityLocked || trialOptions === null || selectedProfile?.status === "draft"}
            value={spec.pack ?? ""}
            onChange={(event) => {
              setRequestedPack(null);
              update("pack", event.target.value || null);
            }}
          >
            <option value="">選択なし</option>
            {compatiblePacks.map((option) => {
              const selector = `${option.id}@${option.version}`;
              return (
                <option key={selector} value={selector}>
                  {selector} · {option.source_label}
                </option>
              );
            })}
          </select>
          {selectedPack !== undefined && (
            <small className="trial-field-hint" data-testid="trial-pack-source">
              {selectedPack.profile} × {selectedPack.intent} · 供給元: {selectedPack.source_label}
            </small>
          )}
          {selectedProfile?.status === "draft" && (
            <small className="trial-field-hint" data-testid="trial-draft-pack-note">
              下書きプロファイルでは検証パックは「選択なし」固定です。
            </small>
          )}
          {packPreselectionWarning && (
            <small className="trial-field-hint" data-testid="trial-pack-preselection-warning" role="status">
              このパックは現在のプロファイル / 目的では選べません。
            </small>
          )}
        </label>
        <fieldset className="trial-role-fields" data-testid="trial-executor-role">
          <legend>Executor / 実行</legend>
          <div className="trial-role-controls">
            <label>
              実行プロバイダー
              <select
                data-testid="trial-provider"
                disabled={launchIdentityLocked || trialOptions === null}
                value={spec.provider}
                onChange={(event) => {
                  update("provider", event.target.value);
                  setProviderChanged(true);
                }}
              >
                {trialOptions === null ? (
                  <option value={spec.provider}>プロバイダーを読み込み中…</option>
                ) : (
                  <>
                    {trialOptions.providers.map((option) => (
                      <option
                        disabled={
                          option.id === OPENAI_COMPATIBLE_PROVIDER &&
                          !openaiCompatibleConfigured
                        }
                        key={option.id}
                        value={option.id}
                      >
                        {option.label}
                      </option>
                    ))}
                    {!trialOptions.providers.some(
                      (option) => option.id === OPENAI_COMPATIBLE_PROVIDER,
                    ) && (
                      <option
                        disabled={!openaiCompatibleConfigured}
                        value={OPENAI_COMPATIBLE_PROVIDER}
                      >
                        {OPENAI_COMPATIBLE_LABEL}
                      </option>
                    )}
                  </>
                )}
              </select>
            </label>
            <label>
              実行モデル
              <input
                aria-describedby={describedBy(
                  run.providerChanged ? "trial-provider-model-hint" : null,
                  executorModelUnknown ? "trial-executor-model-warning" : null,
                )}
                data-testid="trial-executor-model"
                disabled={launchIdentityLocked}
                list="trial-executor-provider-model-options"
                placeholder="正確なモデル ID"
                value={spec.model}
                onChange={(event) => update("model", event.target.value)}
              />
              {run.providerChanged && selectedProvider !== undefined && (
                <small
                  className="trial-model-warning"
                  data-testid="trial-provider-model-hint"
                  id="trial-provider-model-hint"
                  role="status"
                >
                  プロバイダーを変更しても実行モデルは自動更新されません。{selectedProvider.model_hint}
                </small>
              )}
              {executorModelUnknown && (
                <small
                  className="trial-model-warning"
                  data-testid="trial-executor-model-warning"
                  id="trial-executor-model-warning"
                  role="status"
                >
                  この実行モデルは取得済みの候補にありません。正確な ID か確認してください。
                </small>
              )}
            </label>
          </div>
        </fieldset>
        <fieldset className="trial-role-fields" data-testid="trial-planner-role">
          <legend>Planner / 計画</legend>
          <div className="trial-role-controls">
            <label>
              計画プロバイダー
              <select
                data-testid="trial-planner-provider"
                disabled={launchIdentityLocked || trialOptions === null}
                value={spec.planner_provider}
                onChange={(event) => update("planner_provider", event.target.value)}
              >
                {trialOptions === null ? (
                  <option value={spec.planner_provider}>プロバイダーを読み込み中…</option>
                ) : (
                  <>
                    {trialOptions.providers.map((option) => (
                      <option
                        disabled={
                          option.id === OPENAI_COMPATIBLE_PROVIDER &&
                          !openaiCompatibleConfigured
                        }
                        key={option.id}
                        value={option.id}
                      >
                        {option.label}
                      </option>
                    ))}
                    {!trialOptions.providers.some(
                      (option) => option.id === OPENAI_COMPATIBLE_PROVIDER,
                    ) && (
                      <option
                        disabled={!openaiCompatibleConfigured}
                        value={OPENAI_COMPATIBLE_PROVIDER}
                      >
                        {OPENAI_COMPATIBLE_LABEL}
                      </option>
                    )}
                  </>
                )}
              </select>
            </label>
            <label>
              計画モデル
              <input
                aria-describedby={plannerModelUnknown ? "trial-planner-model-warning" : undefined}
                data-testid="trial-planner-model"
                disabled={launchIdentityLocked}
                list="trial-planner-provider-model-options"
                placeholder="正確なモデル ID"
                value={spec.planner_model}
                onChange={(event) => update("planner_model", event.target.value)}
              />
              {plannerModelUnknown && (
                <small
                  className="trial-model-warning"
                  data-testid="trial-planner-model-warning"
                  id="trial-planner-model-warning"
                  role="status"
                >
                  この計画モデルは取得済みの候補にありません。正確な ID か確認してください。
                </small>
              )}
            </label>
          </div>
        </fieldset>
        {!openaiCompatibleConfigured && (
          <small
            className="trial-field-hint"
            data-testid="trial-openai-compatible-status"
            role="status"
          >
            {OPENAI_COMPATIBLE_DISABLED_MESSAGE}
          </small>
        )}
        <label>
          Ollama thinking
          <select
            aria-describedby="trial-think-hint"
            data-testid="trial-think"
            disabled={launchIdentityLocked || !ollamaRoleSelected}
            value={spec.think ?? ""}
            onChange={(event) => update("think", (event.target.value || null) as OllamaThink | null)}
          >
            <option value="">指定なし</option>
            <option value="true">true</option>
            <option value="false">false</option>
            <option value="low">low</option>
            <option value="medium">medium</option>
            <option value="high">high</option>
          </select>
          <small className="trial-field-hint" id="trial-think-hint">
            実行または計画プロバイダーに Ollama がある場合だけ指定できます。
          </small>
        </label>
        <datalist id="trial-executor-provider-model-options">
          {executorProviderModels.map((model) => <option key={model} value={model} />)}
        </datalist>
        <datalist id="trial-planner-provider-model-options">
          {plannerProviderModels.map((model) => <option key={model} value={model} />)}
        </datalist>
      </div>
      <fieldset
        className="trial-action-bar trial-request-actions"
        disabled={launchBlockReason !== null}
      >
        <button
          className="secondary-action"
          data-testid="check-contract"
          disabled={busy || launchIdentityLocked}
          onClick={() => void checkContract()}
          type="button"
        >
          契約と見積りを確認
        </button>
      </fieldset>
      {optionsError !== null && <p className="trial-error" role="alert">{optionsError}</p>}
      {error !== null && (
        <div className="trial-error" role="alert">
          <p>{error}</p>
          {errorReconnectSessionId !== null && (
            <button
              className="inline-action"
              data-testid="reconnect-session-link"
              onClick={() => void reconnectExisting(errorReconnectSessionId)}
              type="button"
            >
              セッション {errorReconnectSessionId} に再接続
            </button>
          )}
        </div>
      )}
      <section className="trial-existing-session" aria-labelledby="trial-existing-session-heading">
        <header>
          <h3 id="trial-existing-session-heading">既存セッション</h3>
          <p>リース状態の確認と、既存セッションへの再接続をここで行えます。</p>
        </header>
        <div
          className={`lease-status-card ${workspaceLease?.status ?? "unknown"}`}
          data-testid="workspace-lease-status"
        >
          <div>
            <span>ワークスペースのリース状態</span>
            <strong>{workspaceLeaseLabel(workspaceLease)}</strong>
          </div>
          {workspaceLease !== null && workspaceLease.status !== "idle" && (
            <code data-testid="workspace-lease-session">{workspaceLease.session_id}</code>
          )}
          <p>読み取り専用の確認です。リースの解除や CLI プロセスの起動は行いません。</p>
          <button
            className="secondary-action"
            data-testid="inspect-workspace-lease"
            disabled={busy}
            onClick={() => void inspectWorkspaceLease()}
            type="button"
          >
            ワークスペースのリースを確認
          </button>
        </div>
        <div className="reconnect-card" data-testid="reconnect-card">
          <label htmlFor="reconnect-session">既存セッション ID</label>
          <div>
            <input
              autoCapitalize="none"
              autoComplete="off"
              data-testid="reconnect-session"
              id="reconnect-session"
              onChange={(event) => setReconnectSessionId(event.target.value)}
              spellCheck={false}
              value={reconnectSessionId}
            />
            <button
              className="secondary-action"
              data-testid="reconnect-session-button"
              disabled={busy || reconnectSessionId.trim() === "" || !trialAccessReady}
              onClick={() => void reconnectExisting()}
              type="button"
            >
              監視を再接続
            </button>
          </div>
          <small>GET のみを使用し、別の CLI プロセスは起動しません。</small>
        </div>
      </section>
    </div>
  );
}

function workspaceLeaseLabel(lease: TrialWorkspaceLease | null): string {
  if (lease === null) return "未確認";
  if (lease.status === "recovery_required") return "復旧が必要";
  if (lease.status === "running") return "実行中";
  return "待機中";
}

function unknownDiscoveredModel(model: string, candidates: string[]): boolean {
  return candidates.length > 0 && model.trim() !== "" && !candidates.includes(model);
}

function describedBy(...ids: Array<string | null>): string | undefined {
  const value = ids.filter((id): id is string => id !== null).join(" ");
  return value === "" ? undefined : value;
}

function useProviderModels(provider: string): string[] {
  const [models, setModels] = useState<string[]>([]);

  useEffect(() => {
    if (!localModelProviders.has(provider)) {
      setModels([]);
      return;
    }
    const controller = new AbortController();
    setModels([]);
    void fetch(apiPath("provider-models", new URLSearchParams({ provider })), {
      cache: "no-store",
      signal: controller.signal,
    })
      .then(async (response) => response.ok ? response.json() as Promise<unknown> : [])
      .then((value) => {
        if (!controller.signal.aborted) {
          setModels(
            Array.isArray(value)
              ? value.filter((model): model is string => typeof model === "string")
              : [],
          );
        }
      })
      .catch((reason: unknown) => {
        if (!(reason instanceof DOMException && reason.name === "AbortError")) setModels([]);
      });
    return () => controller.abort();
  }, [provider]);

  return models;
}
