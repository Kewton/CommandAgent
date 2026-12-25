import { spawn } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { homedir, tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const scriptDirectory = dirname(fileURLToPath(import.meta.url));
const guiRoot = resolve(scriptDirectory, "..");
const repositoryRoot = resolve(guiRoot, "..");
const managedPlaywrightPath =
  process.env.COMMANDAGENT_PLAYWRIGHT_PATH ??
  join(homedir(), ".anvil", "tools", "interaction-probe", "node_modules", "playwright");
const outputDirectory = valueArgument(process.argv.slice(2), "--output");
const trialToken = "commandagent-session-index-smoke-token-000000000100";
const rejectedTrialToken = `${trialToken}-wrong`;
const createdSessionId = "0198b9c8-fab8-7000-8000-000000000100";
const existingSessionId = "0198b9c8-fab8-7000-8000-000000000101";
const processGeneration = "0198b9c8-fab8-7000-8000-000000000102";
const scratchRoot = await mkdtemp(join(tmpdir(), "commandagent-session-index-smoke-"));
const require = createRequire(import.meta.url);
const { chromium } = require(managedPlaywrightPath);
const packageMetadata = JSON.parse(
  await readFile(join(managedPlaywrightPath, "package.json"), "utf8"),
);

const cases = [
  { id: "root", buildBasePath: "/", serverBasePath: "/" },
  {
    id: "proxy-commandagent",
    buildBasePath: "/proxy/commandagent/",
    serverBasePath: "/proxy/commandagent",
  },
];
const results = [];

try {
  for (const smokeCase of cases) {
    await runChecked("npm", ["run", "build"], guiRoot, {
      ...process.env,
      GUI_BASE_PATH: smokeCase.buildBasePath,
    });
    const executionRoot = join(scratchRoot, smokeCase.id);
    await mkdir(executionRoot, { recursive: true });
    const server = await startServer(smokeCase.serverBasePath, executionRoot);
    const browser = await chromium.launch({ headless: true });
    try {
      const lifecycle = await probeLifecycle(browser, server.origin, smokeCase.serverBasePath);
      const resultDisplays = await probeTrialResultDisplays(
        browser,
        server.origin,
        smokeCase.serverBasePath,
      );
      const authDisabledPaths = await probeAuthDisabledSessionPaths(
        browser,
        server.origin,
        smokeCase.serverBasePath,
      );
      const sourceMatrix = await probeSourceMatrix(
        browser,
        server.origin,
        smokeCase.serverBasePath,
      );
      const resourceRevalidation = await probeResourceRevalidation(
        browser,
        server.origin,
        smokeCase.serverBasePath,
      );
      const stage4Screens = await probeStage4FollowUpScreens(
        browser,
        server.origin,
        smokeCase.serverBasePath,
      );
      results.push({
        id: smokeCase.id,
        base_path: smokeCase.buildBasePath,
        auth_disabled_paths: authDisabledPaths,
        lifecycle,
        result_displays: resultDisplays,
        resource_revalidation: resourceRevalidation,
        source_matrix: sourceMatrix,
        stage4_screens: stage4Screens,
        ok:
          authDisabledPaths.ok &&
          lifecycle.ok &&
          resultDisplays.ok &&
          resourceRevalidation.ok &&
          sourceMatrix.ok &&
          stage4Screens.ok,
      });
    } finally {
      await browser.close();
      server.stop();
    }
  }
} finally {
  if (results.length === cases.length && results.every((result) => result.ok)) {
    await rm(scratchRoot, { recursive: true, force: true });
  }
}

const report = {
  schema_version: "commandagent.gui-session-index-smoke/v1",
  generated_at: new Date().toISOString(),
  playwright: { source: "managed_interaction_probe", version: packageMetadata.version },
  cases: results,
  ok: results.length === cases.length && results.every((result) => result.ok),
};
if (outputDirectory !== null) {
  await mkdir(outputDirectory, { recursive: true });
  await writeFile(
    join(outputDirectory, "session-index-smoke.json"),
    `${JSON.stringify(report, null, 2)}\n`,
  );
}
console.log(JSON.stringify(report, null, 2));
if (!report.ok) process.exitCode = 1;

async function probeLifecycle(browser, origin, basePath) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
  const liveTaskPayloadBytes = Buffer.byteLength(JSON.stringify(runningSession(createdSessionId)));
  const terminalTaskPayloadBytes = Buffer.byteLength(
    JSON.stringify(terminalSession(createdSessionId)),
  );
  const taskPayloadsBounded =
    liveTaskPayloadBytes < 128 * 1024 && terminalTaskPayloadBytes < 128 * 1024;
  assert(taskPayloadsBounded, "100-task polling projection exceeded 128 KiB");
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: {
        writeText: async (value) => { window.__commandagentCopiedPath = value; },
      },
    });
  });
  await installOpenedDocumentRecorder(page);
  let indexSessions = [];
  let indexCalls = 0;
  let runtimeCalls = 0;
  let maxConcurrentRuntimeCalls = 0;
  const activeRuntimeRequests = new Set();
  let runtimeSession = null;
  let failNextIndex = false;
  let terminalReleased = false;
  let workspaceState = "available";
  const sessionRequests = [];
  const sessionPathRequests = [];
  const recoveryDocumentRequests = [];
  const stopRequests = [];
  let failNextStop = true;

  page.on("request", (request) => {
    if (!isRuntimeStatusRequest(request)) return;
    activeRuntimeRequests.add(request);
    maxConcurrentRuntimeCalls = Math.max(
      maxConcurrentRuntimeCalls,
      activeRuntimeRequests.size,
    );
  });
  const settleRuntimeRequest = (request) => activeRuntimeRequests.delete(request);
  page.on("requestfailed", settleRuntimeRequest);
  page.on("requestfinished", settleRuntimeRequest);

  try {
    await page.route("**/api/**", async (route) => {
      const request = route.request();
      const requestUrl = new URL(request.url());
      const pathname = requestUrl.pathname;
      const method = request.method();
      const authorization = request.headers()["x-commandagent-trial-authorization"];
      if (pathname.endsWith("/api/runtime-status") && method === "GET") {
        runtimeCalls += 1;
        await delay(75);
        await json(route, 200, {
          trial_available: true,
          trial_token_auth_enabled: true,
          session: runtimeSession,
        });
        return;
      }
      if (pathname.endsWith("/api/trial-options") && method === "GET") {
        await json(route, 200, syntheticOptions());
        return;
      }
      if (pathname.endsWith("/api/trial-workspace") && method === "GET") {
        await json(route, 200, { status: "idle" });
        return;
      }
      if (pathname.endsWith("/api/session-proposals") && method === "POST") {
        await json(route, 200, syntheticProposal());
        return;
      }
      if (
        pathname.includes("/api/sessions") &&
        authorization === `Bearer ${rejectedTrialToken}`
      ) {
        sessionRequests.push({ method, pathname });
        await json(route, 401, {
          code: "trial_token_invalid",
          error: "synthetic rejected Trial token",
        });
        return;
      }
      if (pathname.endsWith("/api/sessions") && method === "GET") {
        indexCalls += 1;
        if (failNextIndex) {
          failNextIndex = false;
          await json(route, 503, {
            code: "synthetic_index_refresh_failed",
            error: "synthetic session index refresh failed",
          });
          return;
        }
        await json(route, 200, { sessions: indexSessions, lease: { status: "idle" } });
        return;
      }
      if (pathname.endsWith("/api/sessions") && method === "POST") {
        sessionRequests.push({ method, pathname });
        indexSessions = [runningSummary(createdSessionId)];
        await json(route, 202, {
          id: createdSessionId,
          process_generation: processGeneration,
          started_epoch_seconds: 1_723_769_600,
          gate: "gate_2",
          status: "starting",
          events_path: `.commandagent/runs/${createdSessionId}/events.jsonl`,
        });
        return;
      }
      if (
        pathname.endsWith(`/api/sessions/${createdSessionId}/stop`) && method === "POST"
      ) {
        stopRequests.push({
          authorization,
          body: request.postDataJSON(),
          method,
          pathname,
        });
        if (failNextStop) {
          failNextStop = false;
          await json(route, 409, {
            code: "trial_session_conflict",
            error: "synthetic stale stop boundary",
          });
        } else {
          await json(route, 202, {
            session_id: createdSessionId,
            process_generation: processGeneration,
            status: "stopping",
          });
        }
        return;
      }
      if (pathname.endsWith(`/api/sessions/${createdSessionId}`)) {
        sessionRequests.push({ method, pathname });
        if (terminalReleased) {
          indexSessions = [terminalSummary(createdSessionId)];
          await json(route, 200, terminalSession(createdSessionId));
        } else {
          await json(route, 200, runningSession(createdSessionId));
        }
        return;
      }
      if (
        pathname.endsWith(`/api/sessions/${createdSessionId}/paths`) &&
        method === "GET"
      ) {
        const requestRecord = { authorization, method, pathname };
        sessionRequests.push(requestRecord);
        sessionPathRequests.push(requestRecord);
        await json(route, 200, sessionPaths(createdSessionId, workspaceState));
        return;
      }
      if (pathname.endsWith(`/api/sessions/${createdSessionId}/artifacts`)) {
        await json(route, 200, []);
        return;
      }
      if (pathname.endsWith(`/api/sessions/${createdSessionId}/events`) && method === "GET") {
        await json(route, 200, {
          path: "events.jsonl",
          content: '{"event":"plan_step_failed","step_execution_id":"terminal-step-3"}\n',
        });
        return;
      }
      if (
        pathname.endsWith(`/api/sessions/${createdSessionId}/recovery-document`) &&
        method === "GET"
      ) {
        const path = requestUrl.searchParams.get("path");
        recoveryDocumentRequests.push({ authorization, method, path, pathname });
        await json(route, 200, {
          id: path?.split("/").at(-1) ?? "recovery",
          path,
          content: path?.endsWith(".yaml")
            ? "name: Recovery Plan\nsteps:\n  - rerun verification\n"
            : "Repair the exact final verification failure.\n",
        });
        return;
      }
      await json(route, 404, { error: `unexpected mocked API: ${method} ${pathname}` });
    });

    const prefix = displayBasePath(basePath);
    await page.goto(new URL(`${prefix}try/history/`, origin).href, { waitUntil: "networkidle" });
    const runtimeLiveRegion = await page.locator("[data-testid='runtime-status']").evaluate(
      (node) => ({
        aria_atomic: node.getAttribute("aria-atomic"),
        aria_live: node.getAttribute("aria-live"),
      }),
    );
    const runtimeLiveRegionIsPoliteAtomic =
      runtimeLiveRegion.aria_live === "polite" && runtimeLiveRegion.aria_atomic === "true";
    const authPending = await page.locator("[data-testid='trial-session-auth-required']").innerText();
    assertIncludes(authPending, "認証待ち", "unauthenticated Trial history state");
    assert(indexCalls === 0, `unauthenticated page issued ${indexCalls} index requests`);

    await page.locator("[data-testid='trial-token']").fill(trialToken);
    await waitFor(() => indexCalls >= 1, "initial token index refresh");
    await page.locator("[data-testid='trial-session-freshness']").waitFor();
    await waitFor(
      () => activeRuntimeRequests.size === 0,
      "runtime request settlement before hiding",
    );
    await setDocumentVisibility(page, "hidden");
    await delay(150);
    const hiddenRuntimeCalls = runtimeCalls;
    await delay(3_350);
    const runtimePausedWhileHidden = runtimeCalls === hiddenRuntimeCalls;
    const indexCallsBeforeVisible = indexCalls;
    await setDocumentVisibility(page, "visible");
    await waitFor(() => runtimeCalls > hiddenRuntimeCalls, "visible runtime refresh");
    await waitFor(() => indexCalls > indexCallsBeforeVisible, "visible index refresh");
    const runtimeResumedWhenVisible = runtimeCalls > hiddenRuntimeCalls;
    await waitFor(
      () => activeRuntimeRequests.size === 0,
      "visible runtime refresh settlement",
    );
    const initialIndexCalls = indexCalls;

    runtimeSession = { id: createdSessionId, state: "running" };
    await page
      .locator("[data-testid='runtime-status'][data-session-state='running']")
      .waitFor({ timeout: 10_000 });
    await delay(1_000);
    const noPeriodicIndexPolling = indexCalls === initialIndexCalls && runtimeCalls >= 2;
    runtimeSession = null;
    const terminalRefreshStartedAt = Date.now();
    await page
      .locator("[data-testid='runtime-status'][data-session-state='idle']")
      .waitFor({ timeout: 10_000 });
    const terminalRefreshElapsedMs = Date.now() - terminalRefreshStartedAt;
    const terminalRuntimeRefreshedWithinOneSecond = terminalRefreshElapsedMs <= 1_000;
    await waitFor(() => indexCalls > initialIndexCalls, "runtime running-to-idle refresh");
    const runtimeLeaseRefreshCalls = indexCalls;
    const runtimeMaxConcurrentRequests = maxConcurrentRuntimeCalls;

    await page.goto(new URL(`${prefix}try/`, origin).href, { waitUntil: "networkidle" });
    assert(
      (await page.locator("[data-testid='trial-session-index']").count()) === 0,
      "compose route retained the Trial history list",
    );
    await page.locator("[data-testid='trial-goal']").fill("Synthetic live Trial history probe");
    await page.locator("[data-testid='trial-executor-model']").fill("synthetic-model");
    await page.locator("[data-testid='trial-planner-model']").fill("synthetic-model");
    await page.locator("[data-testid='check-contract']").click();
    await page.locator("[data-testid='gate-one-card']").waitFor();
    const gateOnePriceText = await page.locator(".price-card").innerText();
    const unmeasuredPriceVisible =
      (gateOnePriceText.match(/未計測 \(0 件\)/g) ?? []).length === 2;
    assert(unmeasuredPriceVisible, "unmeasured Gate 1 time and cost were not explicit");
    await page.locator("[data-testid='gate-one-confirm']").check();
    await page.locator("[data-testid='launch-session']").click();
    await page.locator("[data-testid='session-progress']").waitFor();
    const liveTaskProgress = page.locator("[data-testid='current-task-progress']");
    await liveTaskProgress.waitFor();
    const liveTaskText = await liveTaskProgress.innerText();
    assertIncludes(liveTaskText, "現在のフェーズ: implementation", "current task phase");
    assertIncludes(liveTaskText, "現在のタスク: task-100", "current task ID");
    assertIncludes(liveTaskText, "タスク 100 / 100", "current task position");
    const liveTaskCount = await page.locator("[data-testid='task-progress'] .task-list > li").count();
    assert(liveTaskCount === 100, `live task projection rendered ${liveTaskCount} tasks`);
    await page.locator("[data-testid='trial-session-paths'][data-state='available']").waitFor();
    const launchWorkingDirectory = await page
      .locator("[data-testid='trial-working-directory-path']")
      .innerText();
    const launchUrl = new URL(page.url());
    const launchNavigatedToStatus =
      launchUrl.pathname === new URL(`${prefix}try/status/`, origin).pathname &&
      launchUrl.searchParams.get("session") === createdSessionId;

    const stopOpen = page.locator("[data-testid='trial-stop-open']");
    await stopOpen.focus();
    await page.keyboard.press("Enter");
    const stopConfirmation = page.locator("[data-testid='trial-stop-confirmation']");
    await stopConfirmation.waitFor();
    const stopConfirmationExplicit =
      (await stopConfirmation.getAttribute("role")) === "alertdialog" &&
      (await stopConfirmation.innerText()).includes("この実行を中断しますか？");
    const cancelButton = stopConfirmation.getByRole("button", { name: "戻る" });
    const cancelKeyboardFocused = await cancelButton.evaluate(
      (button) => document.activeElement === button,
    );
    await page.keyboard.press("Enter");
    await stopConfirmation.waitFor({ state: "detached" });
    await stopOpen.focus();
    await page.keyboard.press("Space");
    const confirmStop = page.locator("[data-testid='trial-stop-confirm']");
    await confirmStop.focus();
    await page.keyboard.press("Enter");
    const stopError = page.locator("[data-testid='trial-stop-error']");
    await stopError.waitFor();
    const stopFailureExplicit =
      (await stopError.getAttribute("role")) === "alert" &&
      (await stopError.innerText()).includes("停止要求を完了できませんでした");
    const retryStop = stopError.getByRole("button", { name: "停止を再試行" });
    await retryStop.focus();
    await page.keyboard.press("Enter");
    await confirmStop.focus();
    await page.keyboard.press("Enter");
    const stopPending = page.locator("[data-testid='trial-stop-pending']");
    await stopPending.waitFor();
    const stopPendingExplicit =
      (await stopPending.getAttribute("role")) === "status" &&
      (await stopPending.innerText()).includes("停止処理中");
    const stopRequestsBound =
      stopRequests.length === 2 &&
      stopRequests.every((request) =>
        request.method === "POST" &&
        request.authorization === `Bearer ${trialToken}` &&
        request.body.generation === processGeneration
      );

    await page.goto(new URL(`${prefix}try/history/`, origin).href, { waitUntil: "networkidle" });
    const launchedRow = page.locator(`#trial-session-${createdSessionId}`);
    await launchedRow.waitFor();
    const startingText = await launchedRow.innerText();
    assertIncludes(startingText, createdSessionId, "optimistic launch row ID");
    assertIncludes(startingText, "GATE 2（実行） / 実行中", "running history row state");
    const beforeTerminal = indexCalls;
    const activeRouteLink = launchedRow.locator("[data-testid='session-route-link']");
    const expectedStatusHref = `${prefix}try/status/?session=${createdSessionId}`;
    assert(
      (await activeRouteLink.getAttribute("href")) === expectedStatusHref,
      "running history row did not target status",
    );
    terminalReleased = true;
    await activeRouteLink.click();
    await page.locator("[data-testid='terminal-gate']").waitFor();
    await page.waitForFunction(
      (pathname) => window.location.pathname === pathname,
      new URL(`${prefix}try/history/detail/`, origin).pathname,
    );
    await page.locator("[data-testid='trial-session-paths'][data-state='available']").waitFor();
    const terminalWorkingDirectory = await page
      .locator("[data-testid='trial-working-directory-path']")
      .innerText();
    const detailUrl = new URL(page.url());
    const statusNavigatedToDetail =
      detailUrl.pathname === new URL(`${prefix}try/history/detail/`, origin).pathname &&
      detailUrl.searchParams.get("session") === createdSessionId;
    const phaseTiming = page.locator("[data-testid='trial-phase-timing']");
    await phaseTiming.waitFor();
    const phaseTimingText = await phaseTiming.innerText();
    const phaseTimingVisible =
      phaseTimingText.includes("フェーズ別タイムライン") &&
      phaseTimingText.includes("1. implementation") &&
      phaseTimingText.includes("開始時刻") &&
      phaseTimingText.includes("終了時刻") &&
      phaseTimingText.includes("所要時間") &&
      phaseTimingText.includes("トータル処理時間") &&
      phaseTimingText.includes("00:01:05") &&
      (await phaseTiming.locator("time").count()) === 2;
    const wallDurationAndLabel = await phaseTiming.locator("header").evaluate((header) => {
      const wall = header.querySelector("[data-testid='trial-wall-duration']");
      const total = header.querySelector("[data-testid='trial-total-processing-duration']");
      if (!wall || !total) return false;
      const wallBeforeTotal =
        (wall.compareDocumentPosition(total) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0;
      return wallBeforeTotal &&
        (wall.textContent ?? "").includes("00:00:46") &&
        (total.textContent ?? "").includes("トータル処理時間") &&
        (total.textContent ?? "").includes("処理内訳");
    });
    assert(wallDurationAndLabel, "wall duration was not shown before the labeled processing total");
    await page.setViewportSize({ width: 1500, height: 1000 });
    const phaseTimingFitsAt1500 = await phaseTiming.evaluate((section) => {
      const wrapper = section.querySelector(".trial-phase-timing-table");
      const lastHeader = wrapper?.querySelector("thead th:last-child");
      if (!wrapper || !lastHeader) return false;
      const wrapperRect = wrapper.getBoundingClientRect();
      const headerRect = lastHeader.getBoundingClientRect();
      return headerRect.right <= wrapperRect.right + 0.5 &&
        headerRect.left >= wrapperRect.left - 0.5 &&
        wrapper.scrollWidth <= wrapper.clientWidth + 0.5;
    });
    await page.setViewportSize({ width: 1280, height: 1000 });
    assert(phaseTimingFitsAt1500, "the duration column was hidden at 1500 px");
    const terminalAssurance = await page
      .locator("[data-testid='terminal-assurance-summary']")
      .innerText();
    const probeFailureExplained =
      terminalAssurance.includes("独立した動作プローブは実行され") &&
      terminalAssurance.includes("失敗しました") &&
      terminalAssurance.includes("unavailable pack source") &&
      !terminalAssurance.includes("CLI 動作プローブは実行され") &&
      !terminalAssurance.includes("実行されていません");
    assert(probeFailureExplained, `probe failure was hidden: ${terminalAssurance}`);
    const manualRecovery = page.locator("[data-testid='trial-run-identity-recovery-manual']");
    const automaticRecovery = page.locator("[data-testid='trial-run-identity-recovery-status']");
    const recoveryManualApart =
      (await manualRecovery.innerText()).includes("2 回") &&
      (await automaticRecovery.innerText()).includes("現在 0 回目");
    assertIncludes(
      await page
        .locator("[data-testid='task-failed'] [data-testid='task-failure-reason']")
        .first()
        .textContent(),
      "synthetic verification failed",
      "FAILED task reason before recovery actions",
    );

    const failureCard = page.locator("[data-testid='terminal-failure-explanation']");
    await failureCard.waitFor();
    const failureCategoryVisible =
      (await failureCard.getAttribute("data-category")) === "verification" &&
      (await failureCard.getAttribute("data-projection-status")) === "supported";
    const failureSectionOrder = await failureCard.locator("ol > li > h4").allInnerTexts();
    const failureSectionsOrdered = JSON.stringify(failureSectionOrder) === JSON.stringify([
      "1. 失敗した場所",
      "2. 原因",
      "3. 根拠",
      "4. 完了範囲と部分成果物",
      "5. 推奨アクション",
    ]);
    assert(failureSectionsOrdered, `failure sections are out of order: ${failureSectionOrder}`);
    const failureLocationText = await failureCard
      .locator("[data-testid='failure-location']")
      .innerText();
    assertIncludes(failureLocationText, "final-plan-execution", "failure Plan execution");
    assertIncludes(failureLocationText, "verify-build", "failure step");
    const failureEvidenceText = await failureCard
      .locator("[data-testid='failure-evidence']")
      .innerText();
    assertIncludes(failureEvidenceText, "npm run build", "failed command evidence");
    assertIncludes(failureEvidenceText, "exit code: 1", "failed command exit code");
    const failureProgressText = await failureCard
      .locator("[data-testid='failure-progress']")
      .innerText();
    assertIncludes(failureProgressText, "1 / 2", "completed phase progress");
    assertIncludes(failureProgressText, "利用可能", "workspace state");
    const recoveryResolutionNotice = failureCard.locator(
      "[data-testid='recovery-resolution-notice']",
    );
    const recoveryResolutionText = await recoveryResolutionNotice.innerText();
    const rejectedTreatmentExplained =
      (await failureCard.getAttribute("data-treatment-promotion-status")) === "rejected" &&
      recoveryResolutionText.includes("元の control 成果物を保持") &&
      recoveryResolutionText.includes("成功判定用の登録済み検証がない") &&
      recoveryResolutionText.includes("追加の依頼から新しい計画");
    const rejectedRecoveryPlanDisabled = await failureCard
      .locator("[data-testid='propose-recovery-run']")
      .isDisabled();

    const openRepairPrompt = failureCard.locator("[data-testid='open-repair-prompt']");
    await openRepairPrompt.focus();
    await page.keyboard.press("Enter");
    const recoveryViewer = page.locator("[data-testid='trial-file-viewer']");
    await recoveryViewer.waitFor();
    await page.waitForFunction(() =>
      document.querySelector("[data-testid='trial-file-viewer']")?.textContent?.includes(
        "Repair the exact final verification failure",
      ));
    await waitForOpenedDocument(page, "repair_prompt_open", () => {
      const viewer = document.querySelector("[data-testid='trial-file-viewer']");
      const announcement = document.querySelector(
        "[data-testid='trial-document-open-announcement']",
      );
      const bounds = viewer?.getBoundingClientRect();
      return document.activeElement === viewer &&
        announcement?.textContent?.includes("文書を開きました") && bounds !== undefined &&
        bounds.bottom > 0 && bounds.top < window.innerHeight;
    });
    const repairPromptOpened = (await recoveryViewer.innerText()).includes(
      "Repair the exact final verification failure",
    );
    const repairPromptViewerFocusedAndAnnounced = await recoveryViewer.evaluate((viewer) => {
      const announcement = viewer.querySelector(
        "[data-testid='trial-document-open-announcement']",
      )?.textContent ?? "";
      const bounds = viewer.getBoundingClientRect();
      return document.activeElement === viewer && announcement.includes("文書を開きました") &&
        bounds.bottom > 0 && bounds.top < window.innerHeight;
    });
    await failureCard.locator("[data-testid='open-recovery-plan']").click();
    await page.waitForFunction(() =>
      document.querySelector("[data-testid='trial-file-viewer']")?.textContent?.includes(
        "Recovery Plan",
      ));
    await waitForOpenedDocument(page, "recovery_plan_open", () => {
      const viewer = document.querySelector("[data-testid='trial-file-viewer']");
      const announcement = document.querySelector(
        "[data-testid='trial-document-open-announcement']",
      );
      const bounds = viewer?.getBoundingClientRect();
      return document.activeElement === viewer &&
        announcement?.textContent?.includes("文書を開きました") && bounds !== undefined &&
        bounds.bottom > 0 && bounds.top < window.innerHeight;
    });
    const recoveryPlanOpened = (await recoveryViewer.innerText()).includes("Recovery Plan");
    const recoveryPlanViewerFocusedAndAnnounced = await recoveryViewer.evaluate((viewer) => {
      const announcement = viewer.querySelector(
        "[data-testid='trial-document-open-announcement']",
      )?.textContent ?? "";
      const bounds = viewer.getBoundingClientRect();
      return document.activeElement === viewer && announcement.includes("文書を開きました") &&
        bounds.bottom > 0 && bounds.top < window.innerHeight;
    });

    const recoveryCommand = "/ultra-plan-run --profile python-cli \"$(cat .anvil/repairs/repair-build.md)\"";
    const copyRecoveryCommand = failureCard.locator("[data-testid='copy-recovery-command']");
    await copyRecoveryCommand.focus();
    await page.keyboard.press("Enter");
    await page.waitForFunction(
      (expected) => window.__commandagentCopiedPath === expected,
      recoveryCommand,
    );
    const commandCopiedByKeyboard = await copyRecoveryCommand.evaluate(
      (button) => document.activeElement === button,
    );
    const yamlCommand = "/run-ultra-plan .anvil/plans/recovery-build.yaml";
    const copyYamlCommand = failureCard.locator("[data-testid='copy-recovery-yaml-command']");
    await copyYamlCommand.focus();
    await page.keyboard.press("Enter");
    await page.waitForFunction(
      (expected) => window.__commandagentCopiedPath === expected,
      yamlCommand,
    );
    const failureAnnouncement = await failureCard
      .locator("[data-testid='failure-action-announcement']")
      .evaluate((node) => ({
        aria_atomic: node.getAttribute("aria-atomic"),
        aria_live: node.getAttribute("aria-live"),
        text: node.textContent?.trim(),
      }));
    const failureActionLiveRegion =
      failureAnnouncement.aria_atomic === "true" &&
      failureAnnouncement.aria_live === "polite" &&
      failureAnnouncement.text?.includes("自動実行はしていません");

    const mutatingRequestsBeforeApply = sessionRequests.filter(
      (request) => request.method !== "GET",
    ).length;
    const applyRecovery = failureCard.locator("[data-testid='apply-recovery-to-continuation']");
    await applyRecovery.focus();
    await page.keyboard.press("Enter");
    const directiveInput = page.locator("[data-testid='directive-input']");
    await page.waitForFunction(() => document.activeElement?.id === "directive-input");
    const continuationDraft = await directiveInput.inputValue();
    const applyPreparedContinuationOnly =
      continuationDraft.includes("失敗カテゴリ: verification") &&
      continuationDraft.includes("Recovery Plan") &&
      sessionRequests.filter((request) => request.method !== "GET").length ===
        mutatingRequestsBeforeApply;
    assert(applyPreparedContinuationOnly, "recovery apply mutated or omitted the continuation draft");

    const failureHeadingHierarchy = await failureCard.evaluate((node) =>
      Array.from(node.querySelectorAll("h3, h4")).map((heading) => heading.tagName.toLowerCase()),
    );
    const failureHeadingHierarchyValid =
      failureHeadingHierarchy[0] === "h3" &&
      failureHeadingHierarchy.slice(1).every((tag) => tag === "h4");
    const failureActionsHaveAccessibleNames = await failureCard.locator("button").evaluateAll(
      (buttons) => buttons.every((button) =>
        (button.getAttribute("aria-label") ?? button.textContent ?? "").trim().length > 0),
    );
    assert(failureHeadingHierarchyValid, "failure card heading hierarchy is invalid");
    assert(failureActionsHaveAccessibleNames, "failure action has no accessible name");

    const terminalTaskProgress = page.locator("[data-testid='task-progress']");
    await terminalTaskProgress.waitFor();
    const terminalTaskCount = await terminalTaskProgress.locator(".task-list > li").count();
    const executionIntervalCount = await terminalTaskProgress
      .locator("[data-testid='task-execution']")
      .count();
    assert(terminalTaskCount === 101, `terminal task projection rendered ${terminalTaskCount}`);
    assert(executionIntervalCount === 2, "initial and continuation task intervals were merged");
    const terminalTaskText = await terminalTaskProgress.textContent();
    for (const label of [
      "completed（完了）",
      "short-circuited（実行省略）",
      "FAILED（失敗）",
      "interrupted（中断）",
    ]) {
      assertIncludes(terminalTaskText, label, `terminal task label ${label}`);
    }
    const failedTask = terminalTaskProgress.locator("[data-testid='task-failed']").first();
    const failedDetails = failedTask.locator("details");
    const failedSummary = failedTask.locator("summary");
    const failedTaskAutoExpanded =
      (await failedDetails.getAttribute("open")) !== null &&
      (await failedSummary.getAttribute("aria-expanded")) === "true";
    assert(failedTaskAutoExpanded, "FAILED task was not expanded with aria-expanded=true");
    const completedSummary = terminalTaskProgress
      .locator("[data-testid='task-completed'] summary")
      .first();
    await completedSummary.focus();
    await completedSummary.press("Enter");
    await page.waitForFunction(
      (element) => element?.getAttribute("aria-expanded") === "true",
      await completedSummary.elementHandle(),
    );
    const keyboardDisclosureExpanded =
      (await completedSummary.getAttribute("aria-expanded")) === "true";
    assert(keyboardDisclosureExpanded, "task disclosure was not keyboard operable");
    const headingHierarchy = await terminalTaskProgress.evaluate((node) =>
      Array.from(node.querySelectorAll("h3, h4")).map((heading) => heading.tagName.toLowerCase()),
    );
    const headingHierarchyValid =
      headingHierarchy[0] === "h3" && headingHierarchy.slice(1).every((tag) => tag === "h4");
    assert(headingHierarchyValid, `task heading hierarchy is invalid: ${headingHierarchy}`);
    const duplicateStepIdsKeptSeparate =
      (await terminalTaskProgress.locator("summary strong", { hasText: "same-step" }).count()) === 2;
    assert(duplicateStepIdsKeptSeparate, "duplicate Step IDs were merged across execution intervals");
    await failedTask.locator("[data-testid='task-evidence-link']").click();
    const taskEvidenceViewer = page.locator("[data-testid='trial-file-viewer']");
    await taskEvidenceViewer.waitFor();
    await page.waitForFunction(() =>
      document.querySelector("[data-testid='trial-file-viewer']")?.textContent?.includes(
        "plan_step_failed",
      ));
    assertIncludes(await taskEvidenceViewer.innerText(), "plan_step_failed", "task evidence link");
    await page.setViewportSize({ width: 390, height: 844 });
    const taskDetailMobileFits = await page.evaluate(
      () => document.documentElement.scrollWidth <= window.innerWidth,
    );
    const failureDetailMobileFits = await failureCard.evaluate(
      (node) => node.scrollWidth <= node.clientWidth && document.documentElement.scrollWidth <= innerWidth,
    );
    await page.setViewportSize({ width: 1280, height: 1000 });

    const historyLink = page.locator("[data-testid='terminal-session-history-link']");
    const expectedHistoryHref = `${prefix}try/history/#trial-session-${createdSessionId}`;
    assert(
      (await historyLink.getAttribute("href")) === expectedHistoryHref,
      "terminal history link did not target the compact history row",
    );
    await historyLink.click();
    await waitFor(() => indexCalls > beforeTerminal, "terminal history refresh");
    await page.waitForFunction(
      (id) => document.querySelector(`#trial-session-${id}`)?.innerText.includes("GATE 4（要対応） / 失敗"),
      createdSessionId,
    );
    const terminalText = await launchedRow.innerText();
    assertIncludes(terminalText, "GATE 4（要対応） / 失敗", "terminal history state");
    const segmentTexts = await launchedRow
      .locator("[data-testid='session-segment']")
      .allInnerTexts();
    const segmentHistoryExplicit =
      segmentTexts.length === 2 &&
      includesAll(segmentTexts[0], ["初回", "Gate 3（完了） / 完了"]) &&
      includesAll(segmentTexts[1], ["追加依頼 1", "Gate 4（要対応） / 失敗"]);
    assert(
      segmentHistoryExplicit,
      `history row did not expose per-segment results: ${JSON.stringify(segmentTexts)}`,
    );

    assert(
      new URL(page.url()).hash === `#trial-session-${createdSessionId}`,
      "terminal history link did not navigate to its row",
    );
    const terminalRowSelection = await launchedRow.evaluate(
      (row, id) => ({
        targeted: row.getAttribute("data-session-id") === id && `#${row.id}` === location.hash,
        terminal: row.getAttribute("data-terminal"),
      }),
      createdSessionId,
    );
    assert(
      terminalRowSelection.targeted && terminalRowSelection.terminal === "true",
      "terminal history link did not expose the selected terminal row",
    );
    const terminalDiagnosticsCount = await launchedRow
      .locator("[data-testid='session-failure-diagnostics']")
      .count();
    const compactSummaryText = await launchedRow.innerText();
    assertIncludes(compactSummaryText, "プロファイル: python-cli", "history profile summary");
    assertIncludes(compactSummaryText, "目的: 作成", "history intent summary");
    assert(terminalDiagnosticsCount === 0, "history row expanded failure diagnostics");
    const sessionTimes = await launchedRow.locator("time").allInnerTexts();
    const expectedSessionTimes = await page.evaluate((summary) => {
      const formatter = new Intl.DateTimeFormat("ja-JP", {
        dateStyle: "medium",
        timeStyle: "short",
      });
      return [
        `開始: ${formatter.format(new Date(summary.started_epoch_seconds * 1_000))}`,
        `最終更新: ${formatter.format(new Date(summary.modified_epoch_seconds * 1_000))}`,
      ];
    }, terminalSummary(createdSessionId));
    const timeLabelsUseSharedJaJpFormat =
      JSON.stringify(sessionTimes) === JSON.stringify(expectedSessionTimes);

    const freshnessBeforeFailure = await page
      .locator("[data-testid='trial-session-freshness']")
      .innerText();
    failNextIndex = true;
    await page.locator("[data-testid='refresh-trial-sessions']").click();
    const refreshError = page.locator(".session-index-error[role='alert']");
    await refreshError.waitFor();
    assertIncludes(await refreshError.innerText(), "最後に取得できた一覧", "stale data guidance");
    assert((await launchedRow.count()) === 1, "refresh failure removed the last successful row");
    const refreshErrorRetainedLastSuccess = (await launchedRow.count()) === 1;
    const freshnessAfterFailure = await page
      .locator("[data-testid='trial-session-freshness']")
      .innerText();
    assert(
      freshnessAfterFailure === freshnessBeforeFailure,
      "failed refresh changed the last-success freshness value",
    );

    const beforeFocus = indexCalls;
    await page.evaluate(() => window.dispatchEvent(new Event("focus")));
    await waitFor(() => indexCalls > beforeFocus, "focus refresh");
    await refreshError.waitFor({ state: "hidden" });
    const beforeVisibility = indexCalls;
    await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
    await waitFor(() => indexCalls > beforeVisibility, "visible-tab refresh");
    const focusRevalidated = indexCalls > beforeFocus;
    const visibilityRevalidated = indexCalls > beforeVisibility;

    const reconnectLink = launchedRow.locator("[data-testid='session-route-link']");
    assert(
      (await reconnectLink.getAttribute("href")) ===
        `${prefix}try/history/detail/?session=${createdSessionId}`,
      "terminal session row did not target detail",
    );
    const requestOffset = sessionRequests.length;
    await Promise.all([
      page.waitForNavigation({ waitUntil: "networkidle" }),
      reconnectLink.click(),
    ]);
    await page.locator("[data-testid='terminal-gate']").waitFor();
    await page.locator("[data-testid='trial-session-paths'][data-state='available']").waitFor();
    const historyDetailWorkingDirectory = await page
      .locator("[data-testid='trial-working-directory-path']")
      .innerText();
    const automaticReconnectRestoredResult =
      new URL(page.url()).pathname === new URL(`${prefix}try/history/detail/`, origin).pathname &&
      new URL(page.url()).searchParams.get("session") === createdSessionId;
    const storageKey = await page.evaluate(
      (token) => Object.entries(sessionStorage).find(([, value]) => value === token)?.[0] ?? null,
      trialToken,
    );
    assert(storageKey !== null, "Trial token storage key was not retained after reconnect");
    await page.evaluate(
      ({ key, token }) => sessionStorage.setItem(key, token),
      { key: storageKey, token: rejectedTrialToken },
    );
    await page.reload({ waitUntil: "networkidle" });
    await page.waitForFunction(
      () => document.querySelector("[data-testid='trial-token']")?.value === "",
    );
    const rejectedTokenRemoved = await page.evaluate(
      () => !Object.values(sessionStorage).some((value) => value.includes("-wrong")),
    );
    await page.locator("[data-testid='trial-token']").fill(trialToken);
    await page.locator("[data-testid='terminal-gate']").waitFor();
    await page.locator("[data-testid='trial-session-paths'][data-state='available']").waitFor();
    const reconnectRequests = sessionRequests.slice(requestOffset);
    const reconnectGetOnly =
      reconnectRequests.length > 0 && reconnectRequests.every((request) => request.method === "GET");

    const copyButton = page.locator("[data-testid='copy-working-directory']");
    const copyButtonKeyboardFocused = await page
      .waitForFunction(() => {
        const button = document.querySelector("[data-testid='copy-working-directory']");
        if (!(button instanceof HTMLButtonElement)) return false;
        button.focus();
        return document.activeElement === button;
      })
      .then((focused) => focused.jsonValue());
    await copyButton.press("Enter");
    await page.waitForFunction(
      (expected) => window.__commandagentCopiedPath === expected,
      launchWorkingDirectory,
    );
    const copyAnnouncement = await page
      .locator("[data-testid='trial-copy-announcement']")
      .evaluate((node) => ({
        aria_atomic: node.getAttribute("aria-atomic"),
        aria_live: node.getAttribute("aria-live"),
        text: node.textContent?.trim(),
      }));
    const copyKeyboardAndLiveRegion =
      copyButtonKeyboardFocused &&
      copyAnnouncement.aria_atomic === "true" &&
      copyAnnouncement.aria_live === "polite" &&
      copyAnnouncement.text === "作業ディレクトリのパスをクリップボードにコピーしました。";
    const recordPathsText = await page.locator("[data-testid='trial-run-record-paths']").innerText();
    const workingAndRecordsAreDistinct =
      recordPathsText.includes("実行記録の保存先（作業ディレクトリとは別）") &&
      recordPathsText.includes("events.jsonl") &&
      recordPathsText.includes("summary.md") &&
      !recordPathsText.includes(launchWorkingDirectory);

    workspaceState = "missing";
    await page.reload({ waitUntil: "networkidle" });
    await page.locator("[data-testid='trial-session-paths'][data-state='missing']").waitFor();
    const missingWorkspaceText = await page
      .locator("[data-testid='trial-working-directory-missing']")
      .innerText();
    const missingWorkspaceIsExplicit =
      missingWorkspaceText.includes("削除済み") &&
      missingWorkspaceText.includes("生成コードや実行対象が残っている状態ではありません");
    const missingWorkingDirectory = await page
      .locator("[data-testid='trial-working-directory-path']")
      .innerText();
    await page.setViewportSize({ width: 390, height: 844 });
    const mobileWorkspaceFits = await page.locator("[data-testid='trial-session-paths']").evaluate(
      (node) => node.scrollWidth <= node.clientWidth && document.documentElement.scrollWidth <= innerWidth,
    );
    const workspacePathConsistent =
      launchWorkingDirectory === terminalWorkingDirectory &&
      terminalWorkingDirectory === historyDetailWorkingDirectory &&
      historyDetailWorkingDirectory === missingWorkingDirectory;
    const pathRequestsAreAuthenticatedGetOnly =
      sessionPathRequests.length >= 4 &&
      sessionPathRequests.every(
        (request) =>
          request.method === "GET" && request.authorization === `Bearer ${trialToken}`,
      );

    const runtimeBadgeReconnect = await probeRuntimeBadgeReconnect(
      browser,
      origin,
      basePath,
    );
    const routeOwnership = await probeRouteOwnership(browser, origin, basePath);

    return {
      initial_index_calls: initialIndexCalls,
      runtime_calls: runtimeCalls,
      runtime_max_concurrent_requests: runtimeMaxConcurrentRequests,
      runtime_paused_while_hidden: runtimePausedWhileHidden,
      runtime_resumed_when_visible: runtimeResumedWhenVisible,
      terminal_refresh_elapsed_ms: terminalRefreshElapsedMs,
      terminal_runtime_refreshed_within_one_second: terminalRuntimeRefreshedWithinOneSecond,
      runtime_lease_refresh_calls: runtimeLeaseRefreshCalls,
      final_index_calls: indexCalls,
      no_periodic_index_polling: noPeriodicIndexPolling,
      optimistic_starting_text: startingText,
      terminal_text: terminalText,
      segment_history_explicit: segmentHistoryExplicit,
      segment_texts: segmentTexts,
      runtime_live_region: runtimeLiveRegion,
      terminal_row_targeted: terminalRowSelection.targeted,
      terminal_row_compact: terminalDiagnosticsCount === 0,
      unmeasured_price_visible: unmeasuredPriceVisible,
      launch_navigated_to_status: launchNavigatedToStatus,
      stop_confirmation_explicit: stopConfirmationExplicit,
      stop_cancel_keyboard_focused: cancelKeyboardFocused,
      stop_failure_explicit: stopFailureExplicit,
      stop_pending_explicit: stopPendingExplicit,
      stop_requests: stopRequests,
      stop_requests_bound: stopRequestsBound,
      status_navigated_to_detail: statusNavigatedToDetail,
      live_task_text: liveTaskText,
      live_task_count: liveTaskCount,
      terminal_task_count: terminalTaskCount,
      live_task_payload_bytes: liveTaskPayloadBytes,
      terminal_task_payload_bytes: terminalTaskPayloadBytes,
      task_payloads_bounded: taskPayloadsBounded,
      execution_interval_count: executionIntervalCount,
      duplicate_step_ids_kept_separate: duplicateStepIdsKeptSeparate,
      failed_task_auto_expanded: failedTaskAutoExpanded,
      keyboard_disclosure_expanded: keyboardDisclosureExpanded,
      heading_hierarchy_valid: headingHierarchyValid,
      task_detail_mobile_fits: taskDetailMobileFits,
      failure_category_visible: failureCategoryVisible,
      failure_sections_ordered: failureSectionsOrdered,
      repair_prompt_opened: repairPromptOpened,
      recovery_plan_opened: recoveryPlanOpened,
      recovery_documents_focus_viewer_and_announce:
        repairPromptViewerFocusedAndAnnounced && recoveryPlanViewerFocusedAndAnnounced,
      recovery_document_requests: recoveryDocumentRequests,
      recovery_documents_authenticated_get_only:
        recoveryDocumentRequests.length === 2 &&
        recoveryDocumentRequests.every(
          (request) =>
            request.method === "GET" && request.authorization === `Bearer ${trialToken}`,
        ),
      recovery_command_copied_by_keyboard: commandCopiedByKeyboard,
      failure_action_live_region: failureActionLiveRegion,
      apply_prepared_continuation_only: applyPreparedContinuationOnly,
      failure_heading_hierarchy_valid: failureHeadingHierarchyValid,
      failure_actions_have_accessible_names: failureActionsHaveAccessibleNames,
      failure_detail_mobile_fits: failureDetailMobileFits,
      rejected_treatment_explained: rejectedTreatmentExplained,
      rejected_recovery_plan_disabled: rejectedRecoveryPlanDisabled,
      phase_timing_visible: phaseTimingVisible,
      wall_duration_and_label: wallDurationAndLabel,
      phase_timing_fits_at_1500: phaseTimingFitsAt1500,
      probe_failure_explained: probeFailureExplained,
      recovery_manual_apart: recoveryManualApart,
      time_labels_use_shared_ja_jp_format: timeLabelsUseSharedJaJpFormat,
      refresh_error_retained_last_success: refreshErrorRetainedLastSuccess,
      focus_revalidated: focusRevalidated,
      visibility_revalidated: visibilityRevalidated,
      reconnect_requests: reconnectRequests,
      reconnect_get_only: reconnectGetOnly,
      launch_working_directory: launchWorkingDirectory,
      terminal_working_directory: terminalWorkingDirectory,
      history_detail_working_directory: historyDetailWorkingDirectory,
      workspace_path_consistent: workspacePathConsistent,
      path_requests: sessionPathRequests,
      path_requests_authenticated_get_only: pathRequestsAreAuthenticatedGetOnly,
      copy_keyboard_and_live_region: copyKeyboardAndLiveRegion,
      copy_announcement: copyAnnouncement,
      working_and_records_are_distinct: workingAndRecordsAreDistinct,
      missing_workspace_is_explicit: missingWorkspaceIsExplicit,
      mobile_workspace_fits: mobileWorkspaceFits,
      automatic_reconnect_restored_result: automaticReconnectRestoredResult,
      rejected_token_removed: rejectedTokenRemoved,
      runtime_badge_navigated: runtimeBadgeReconnect.navigated,
      runtime_badge_reconnected: runtimeBadgeReconnect.reconnected,
      runtime_reconnect_requests: runtimeBadgeReconnect.requests,
      route_ownership: routeOwnership,
      ok:
        noPeriodicIndexPolling &&
        reconnectGetOnly &&
        workspacePathConsistent &&
        pathRequestsAreAuthenticatedGetOnly &&
        copyKeyboardAndLiveRegion &&
        workingAndRecordsAreDistinct &&
        missingWorkspaceIsExplicit &&
        mobileWorkspaceFits &&
        automaticReconnectRestoredResult &&
        rejectedTokenRemoved &&
        runtimeMaxConcurrentRequests === 1 &&
        runtimePausedWhileHidden &&
        runtimeResumedWhenVisible &&
        terminalRuntimeRefreshedWithinOneSecond &&
        runtimeLiveRegionIsPoliteAtomic &&
        terminalRowSelection.targeted &&
        terminalRowSelection.terminal === "true" &&
        segmentHistoryExplicit &&
        terminalDiagnosticsCount === 0 &&
        unmeasuredPriceVisible &&
        launchNavigatedToStatus &&
        stopConfirmationExplicit &&
        cancelKeyboardFocused &&
        stopFailureExplicit &&
        stopPendingExplicit &&
        stopRequestsBound &&
        statusNavigatedToDetail &&
        liveTaskCount === 100 &&
        terminalTaskCount === 101 &&
        taskPayloadsBounded &&
        executionIntervalCount === 2 &&
        duplicateStepIdsKeptSeparate &&
        failedTaskAutoExpanded &&
        keyboardDisclosureExpanded &&
        headingHierarchyValid &&
        taskDetailMobileFits &&
        failureCategoryVisible &&
        failureSectionsOrdered &&
        repairPromptOpened &&
        recoveryPlanOpened &&
        repairPromptViewerFocusedAndAnnounced &&
        recoveryPlanViewerFocusedAndAnnounced &&
        recoveryDocumentRequests.length === 2 &&
        recoveryDocumentRequests.every(
          (request) =>
            request.method === "GET" && request.authorization === `Bearer ${trialToken}`,
        ) &&
        commandCopiedByKeyboard &&
        failureActionLiveRegion &&
        applyPreparedContinuationOnly &&
        failureHeadingHierarchyValid &&
        failureActionsHaveAccessibleNames &&
        failureDetailMobileFits &&
        rejectedTreatmentExplained &&
        rejectedRecoveryPlanDisabled &&
        phaseTimingVisible &&
        wallDurationAndLabel &&
        phaseTimingFitsAt1500 &&
        probeFailureExplained &&
        recoveryManualApart &&
        timeLabelsUseSharedJaJpFormat &&
        refreshErrorRetainedLastSuccess &&
        focusRevalidated &&
        visibilityRevalidated &&
        runtimeBadgeReconnect.ok &&
        routeOwnership.ok,
    };
  } finally {
    await page.close();
  }
}

async function probeStage4FollowUpScreens(browser, origin, basePath) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
  const id = existingSessionId;
  const selectedHash = `sha256:${"a".repeat(64)}`;
  const followUp = {
    state: "failed",
    permission: "only_these_files",
    targets: ["cli/main.py"],
    changed_files: ["cli/main.py"],
    changed_file_count: 1,
    changes: [{ path: "cli/main.py", change: "modified" }],
    out_of_target_files: ["notes.txt"],
    out_of_target_count: 1,
    excluded_locations: [".commandagent"],
    check_results: [{ id: "verify:npm test", result: "failed" }],
    stop_reason: "follow-up confirmation still pending: notes.txt [out-of-target]",
    confirmed: false,
    inspection_incomplete: false,
  };
  const pendingSession = {
    ...terminalSession(id),
    gate: "gate_2",
    status: "verdict_pending",
    verdict: null,
    follow_up: {
      ...followUp,
      state: "verdict_pending",
    },
  };
  const passedFollowUp = {
    ...followUp,
    state: "passed",
    changed_files: [],
    changed_file_count: 0,
    changes: [],
    out_of_target_files: [],
    out_of_target_count: 0,
    excluded_locations: [],
    check_results: [{ id: "pinned_contract", result: "passed" }],
    stop_reason: "completed",
    confirmed: true,
  };
  const passedSession = {
    ...terminalSession(id),
    gate: "gate_3",
    status: "completed",
    verdict: "full_success",
    assurance: "full",
    assurance_reason: null,
    stop_reason: "completed",
    next_action: "none",
    failure_explanation: null,
    failure_diagnostics: { stop_reason: null, release_gate_reasons: [], probe_findings: [] },
    follow_up: passedFollowUp,
  };
  const terminal = { ...terminalSession(id), follow_up: followUp };
  let currentSession = terminal;
  let checkAgainMode = "failed";
  let confirmationStatus = 202;
  let proposalGate = "gate_3";
  const directiveRequests = [];
  const confirmationRequests = [];
  const checkAgainBodies = [];
  let checkAgainRequests = 0;
  try {
    await page.route("**/api/**", async (route) => {
      const request = route.request();
      const pathname = new URL(request.url()).pathname;
      const method = request.method();
      if (pathname.endsWith("/api/runtime-status") && method === "GET") {
        await json(route, 200, {
          trial_available: true,
          trial_token_auth_enabled: false,
          session: null,
        });
      } else if (pathname.endsWith("/api/trial-options") && method === "GET") {
        await json(route, 200, syntheticOptions());
      } else if (pathname.endsWith(`/api/sessions/${id}`) && method === "GET") {
        await json(route, 200, currentSession);
      } else if (
        pathname.endsWith(`/api/sessions/${id}/paths`) &&
        method === "GET"
      ) {
        await json(route, 200, sessionPaths(id, "available"));
      } else if (
        pathname.endsWith(`/api/sessions/${id}/artifacts`) &&
        method === "GET"
      ) {
        await json(route, 200, []);
      } else if (
        pathname.endsWith(`/api/sessions/${id}/directives/check-again`) &&
        method === "POST"
      ) {
        checkAgainRequests += 1;
        const body = request.postDataJSON();
        checkAgainBodies.push(body);
        if (checkAgainMode === "passed") {
          currentSession = passedSession;
          await json(route, 200, {
            directive_hash: selectedHash,
            directive_round: 1,
            target_run_id: id,
            state: "passed",
            confirmed: true,
            inspection_incomplete: false,
            confirmation_source: "confirmed by the child's last acceptance",
            stop_reason: "completed",
            changed_files: [],
            changed_file_count: 0,
            changes: [],
            out_of_target_files: [],
            out_of_target_count: 0,
            excluded_locations: [],
            permission: "only_these_files",
            targets: ["cli/main.py"],
            check_results: [{ id: "pinned_contract", result: "passed" }],
          });
        } else {
          await json(route, 200, {
            directive_hash: selectedHash,
            directive_round: 1,
            target_run_id: id,
            state: "failed",
            confirmed: false,
            inspection_incomplete: false,
            stop_reason: "could not confirm. Make another follow-up request.",
            changed_files: ["cli/main.py"],
            changed_file_count: 1,
            changes: [{ path: "cli/main.py", change: "modified" }],
            out_of_target_files: [],
            out_of_target_count: 0,
            excluded_locations: [],
            permission: "only_these_files",
            targets: ["cli/main.py"],
            check_results: [{ id: "child_last_acceptance", result: "not run" }],
          });
        }
      } else if (
        pathname.endsWith(`/api/sessions/${id}/directives`) &&
        method === "POST"
      ) {
        const body = request.postDataJSON();
        directiveRequests.push(body);
        if (body.permission === undefined) {
          if (proposalGate === "gate_4") {
            await json(route, 200, {
              directive_hash: selectedHash,
              directive_round: 1,
              issued_gate: "gate_4",
              scrubbed_directive: body.directive,
              confirmation_required: true,
            });
          } else {
            await json(route, 200, {
              directive_hash: null,
              directive_round: 2,
              issued_gate: "gate_3",
              scrubbed_directive: body.directive,
              confirmation_required: false,
              proposal_version: 2,
              target_run_id: id,
              selection_required: true,
              permission_options: ["only_these_files", "any_file"],
              suggested_targets: ["cli/main.py"],
              permission: null,
              targets: [],
            });
          }
        } else {
          await json(route, 200, {
            directive_hash: selectedHash,
            directive_round: 2,
            issued_gate: "gate_3",
            scrubbed_directive: body.directive,
            confirmation_required: true,
            proposal_version: 2,
            target_run_id: id,
            selection_required: false,
            permission_options: ["only_these_files", "any_file"],
            suggested_targets: ["cli/main.py"],
            permission: body.permission,
            targets: body.targets,
          });
        }
      } else if (
        pathname.includes(`/api/sessions/${id}/directives/`) &&
        !pathname.endsWith("/check-again") &&
        method === "POST"
      ) {
        const body = request.postDataJSON();
        confirmationRequests.push(body);
        if (confirmationStatus === 412) {
          await json(route, 412, {
            code: "trial_confirmation_stale",
            error: "confirmation is stale; prepare the directive again",
          });
        } else {
          await json(route, 202, {
            directive_hash: selectedHash,
            directive_round: proposalGate === "gate_4" ? 1 : 2,
            target_run_id: id,
            continuation_plan: ".commandagent/plans/round2.yaml",
            process_generation: processGeneration,
            status: "starting",
          });
        }
      } else {
        await json(route, 404, {
          error: `unexpected stage-4 API: ${method} ${pathname}`,
        });
      }
    });

    const prefix = displayBasePath(basePath);
    const detailUrl = new URL(`${prefix}try/history/detail/?session=${id}`, origin).href;
    const statusUrl = new URL(`${prefix}try/status/?session=${id}`, origin).href;
    const gotoDetail = async (session) => {
      currentSession = session;
      for (let attempt = 0; ; attempt += 1) {
        try {
          await page.goto(detailUrl, { waitUntil: "networkidle" });
          break;
        } catch (reason) {
          if (attempt >= 2 || !String(reason).includes("ERR_ABORTED")) throw reason;
          await page.waitForTimeout(50);
        }
      }
      await page.locator("[data-testid='terminal-gate']").waitFor();
    };
    const waitForConfirmationResponse = () => page.waitForResponse((response) => {
      const url = new URL(response.url());
      return response.request().method() === "POST" &&
        url.pathname.includes(`/api/sessions/${id}/directives/`) &&
        !url.pathname.endsWith("/check-again");
    });

    await gotoDetail(terminal);
    const summary = page.locator("[data-testid='follow-up-summary']");
    await summary.waitFor();
    const stateBefore = await page.locator("[data-testid='follow-up-state']").innerText();
    const stopBefore = await page.locator("[data-testid='follow-up-stop-reason']").innerText();
    const changedBefore = await page.locator("[data-testid='follow-up-changed-files']").innerText();
    const outOfTargetBefore = await page
      .locator("[data-testid='follow-up-out-of-target-files']")
      .innerText();
    const singleButton = (await page.locator("[data-testid='follow-up-check-again']").count()) === 1;
    const noProgressOrCancel =
      (await summary.locator("[role='progressbar']").count()) === 0 &&
      (await summary.getByRole("button", { name: /キャンセル|中止/ }).count()) === 0;
    await page.locator("[data-testid='follow-up-check-again']").click();
    await page.waitForFunction(() =>
      document.querySelector("[data-testid='follow-up-stop-reason']")?.textContent?.includes(
        "could not confirm. Make another follow-up request.",
      ));
    const stateAfter = await page.locator("[data-testid='follow-up-state']").innerText();
    const stopAfter = await page.locator("[data-testid='follow-up-stop-reason']").innerText();
    const checkAgainRequestOk = checkAgainRequests === 1 &&
      checkAgainBodies[0] !== null && Object.keys(checkAgainBodies[0]).length === 0;

    await page.locator("[data-testid='directive-input']").fill("update cli/main.py");
    await page.getByRole("button", { name: "追加の依頼を確認用に準備" }).click();
    const onlyButton = page.locator("[data-testid='directive-permission-only-these-files']");
    const anyButton = page.locator("[data-testid='directive-permission-any-file']");
    await onlyButton.waitFor();
    const suggestionRequest = directiveRequests[0] ?? {};
    const suggestionOnlyRequest =
      suggestionRequest.directive === "update cli/main.py" &&
      !("permission" in suggestionRequest) && !("targets" in suggestionRequest);
    const permissionNeverPreselected =
      (await onlyButton.getAttribute("aria-pressed")) === "false" &&
      (await anyButton.getAttribute("aria-pressed")) === "false";
    const suggestionPreselected = await page
      .locator("[data-testid='directive-suggested-target']")
      .isChecked();
    const noReceiptBeforePermission =
      (await page.locator("[data-testid='directive-receipt']").count()) === 0;
    await onlyButton.click();
    const permissionPressed =
      (await onlyButton.getAttribute("aria-pressed")) === "true" &&
      (await anyButton.getAttribute("aria-pressed")) === "false";
    const targetVisible = (await page.locator("[data-testid='directive-targets']").innerText())
      .includes("cli/main.py");
    const targetDraftInput = page.locator("[data-testid='directive-target-input']");
    const prepareSelection = page.locator("[data-testid='directive-selection-prepare']");
    await targetDraftInput.fill("cli/extra.py");
    const draftDisablesPrepare = await prepareSelection.isDisabled();
    await targetDraftInput.fill("");
    const clearedDraftEnablesPrepare = !(await prepareSelection.isDisabled());
    await prepareSelection.click();
    await page.locator("[data-testid='directive-receipt']").waitFor();
    const selectionRequest = directiveRequests[1] ?? {};
    const selectionBoundRequest =
      selectionRequest.directive === "update cli/main.py" &&
      selectionRequest.permission === "only_these_files" &&
      Array.isArray(selectionRequest.targets) &&
      selectionRequest.targets.length === 1 &&
      selectionRequest.targets[0] === "cli/main.py";
    const receiptText = await page.locator("[data-testid='directive-receipt']").innerText();
    const receiptShowsSelection =
      receiptText.includes(selectedHash) &&
      receiptText.includes("only_these_files") &&
      receiptText.includes("cli/main.py") &&
      !(await page.getByRole("button", { name: "確認して追加の依頼を実行" }).isDisabled());
    const onlyConfirmationResponse = waitForConfirmationResponse();
    await page.getByRole("button", { name: "確認して追加の依頼を実行" }).click();
    await onlyConfirmationResponse;
    const onlyConfirmation = confirmationRequests[0] ?? {};
    const onlyConfirmationBodyOk =
      onlyConfirmation.permission === "only_these_files" &&
      Array.isArray(onlyConfirmation.targets) &&
      onlyConfirmation.targets.length === 1 &&
      onlyConfirmation.targets[0] === "cli/main.py" &&
      Object.keys(onlyConfirmation).length === 2;

    await gotoDetail(terminal);
    await page.locator("[data-testid='directive-input']").fill("update notes");
    await page.getByRole("button", { name: "追加の依頼を確認用に準備" }).click();
    await onlyButton.waitFor();
    await anyButton.click();
    const anyFileSuggestion = directiveRequests[2] ?? {};
    const anyFileSuggestionOk =
      anyFileSuggestion.directive === "update notes" &&
      !("permission" in anyFileSuggestion) &&
      !("targets" in anyFileSuggestion);
    await page.locator("[data-testid='directive-selection-prepare']").click();
    await page.locator("[data-testid='directive-receipt']").waitFor();
    const anyFileRequest = directiveRequests[3] ?? {};
    const anyFileSelectionOk =
      anyFileSuggestionOk &&
      anyFileRequest.directive === "update notes" &&
      anyFileRequest.permission === "any_file" &&
      Array.isArray(anyFileRequest.targets) &&
      anyFileRequest.targets.length === 0;
    const anyFileRequestOk =
      anyFileRequest.permission === "any_file" &&
      Array.isArray(anyFileRequest.targets) &&
      anyFileRequest.targets.length === 0;
    const anyConfirmationResponse = waitForConfirmationResponse();
    await page.getByRole("button", { name: "確認して追加の依頼を実行" }).click();
    await anyConfirmationResponse;
    const anyConfirmation = confirmationRequests[1] ?? {};
    const anyConfirmationBodyOk =
      anyConfirmation.permission === "any_file" &&
      Array.isArray(anyConfirmation.targets) &&
      anyConfirmation.targets.length === 0 &&
      Object.keys(anyConfirmation).length === 2;

    await gotoDetail(terminal);
    checkAgainMode = "passed";
    await page.locator("[data-testid='follow-up-check-again']").click();
    await page.waitForFunction(() =>
      document.querySelector("[data-testid='terminal-result-heading']")?.textContent ===
        "すべての必須チェックに合格しました" &&
      document.title === "✔ すべての必須チェックに合格しました | CommandAgent");
    const passedHeading = await page.locator("[data-testid='terminal-result-heading']").innerText();
    const passedSummary = await page.locator("[data-testid='terminal-verdict-summary']").innerText();
    const passedFollowUpState = await page.locator("[data-testid='follow-up-state']").innerText();
    const passedTitle = await page.title();
    const passedCheckAgain = checkAgainBodies[1] ?? {};
    const passedCheckAgainOk =
      passedHeading === "すべての必須チェックに合格しました" &&
      passedSummary.includes("実行は完了しました") &&
      passedSummary.includes("合格") &&
      passedTitle === "✔ すべての必須チェックに合格しました | CommandAgent" &&
      passedFollowUpState === "passed" &&
      Object.keys(passedCheckAgain).length === 0;

    currentSession = pendingSession;
    checkAgainMode = "passed";
    await page.goto(statusUrl, { waitUntil: "networkidle" });
    await page.locator("[data-testid='session-progress']").waitFor();
    await summary.waitFor();
    const pendingLiveStyle = await page.evaluate(() => {
      const live = document.querySelector("[data-testid='session-progress'] .live-label");
      const dot = live?.querySelector("i");
      const colorProbe = (value) => {
        const node = document.createElement("span");
        node.style.color = value;
        document.body.append(node);
        const color = getComputedStyle(node).color;
        node.remove();
        return color;
      };
      const running = document.createElement("span");
      running.className = "live-label connected";
      const runningDot = document.createElement("i");
      running.append(runningDot);
      document.body.append(running);
      const runningColor = getComputedStyle(runningDot).backgroundColor;
      running.remove();
      return {
        text: live?.innerText ?? "",
        labelColor: live ? getComputedStyle(live).color : "",
        markColor: dot ? getComputedStyle(dot).backgroundColor : "",
        marker: live ? getComputedStyle(live, "::before").content : "",
        warning: colorProbe("var(--warning)"),
        success: colorProbe("var(--success)"),
        runningColor,
      };
    });
    const pendingStatusLabel = pendingLiveStyle.text;
    const pendingLiveColorsOk =
      pendingLiveStyle.markColor === pendingLiveStyle.warning &&
      pendingLiveStyle.labelColor === pendingLiveStyle.warning &&
      pendingLiveStyle.markColor !== pendingLiveStyle.runningColor &&
      pendingLiveStyle.markColor !== pendingLiveStyle.success &&
      pendingLiveStyle.marker.includes("!");
    const pendingStateField = await page.locator("[data-testid='follow-up-state']").innerText();
    const pendingCheckAgain = page.locator("[data-testid='follow-up-check-again']");
    const pendingSingleButton = (await pendingCheckAgain.count()) === 1;
    const pendingCheckAgainEnabled = !(await pendingCheckAgain.isDisabled());
    await pendingCheckAgain.click();
    await page.waitForFunction(() =>
      window.location.pathname.includes("/try/history/detail/") &&
      document.querySelector("[data-testid='terminal-result-heading']")?.textContent ===
        "すべての必須チェックに合格しました");
    const pendingBody = checkAgainBodies[2] ?? {};
    const pendingCheckAgainBodyOk = Object.keys(pendingBody).length === 0;
    const pendingMovedToDetail =
      new URL(page.url()).pathname.includes("/try/history/detail/") &&
      (await page.locator("[data-testid='terminal-result-heading']").innerText()) ===
        "すべての必須チェックに合格しました";

    currentSession = terminal;
    proposalGate = "gate_4";
    confirmationStatus = 412;
    checkAgainMode = "failed";
    await gotoDetail(terminal);
    await page.locator("[data-testid='directive-input']").fill("gate four follow up");
    await page.getByRole("button", { name: "追加の依頼を確認用に準備" }).click();
    await page.locator("[data-testid='directive-receipt']").waitFor();
    const gateFourNoSelection =
      (await page.locator("[data-testid='directive-permission-options']").count()) === 0;
    const staleConfirmationResponse = waitForConfirmationResponse();
    await page.getByRole("button", { name: "確認して追加の依頼を実行" }).click();
    await staleConfirmationResponse;
    const gateFourConfirmation = confirmationRequests[2] ?? {};
    const gateFourConfirmationBodyOk = Object.keys(gateFourConfirmation).length === 0;
    await page.waitForFunction(() =>
      document.querySelector("[data-testid='directive-receipt']") === null && [
        ...document.querySelectorAll("button"),
      ].some((button) =>
        button.textContent?.includes("追加の依頼を確認用に準備") && !button.disabled));
    const staleClearsReceipt =
      (await page.locator("[data-testid='directive-receipt']").count()) === 0;

    return {
      ok:
        stateBefore === "failed" &&
        stopBefore.includes("follow-up confirmation still pending") &&
        changedBefore.includes("cli/main.py") &&
        outOfTargetBefore.includes("notes.txt") &&
        singleButton &&
        noProgressOrCancel &&
        checkAgainRequestOk &&
        stopAfter.includes("could not confirm. Make another follow-up request.") &&
        stateAfter === "failed" &&
        suggestionOnlyRequest &&
        permissionNeverPreselected &&
        suggestionPreselected &&
        noReceiptBeforePermission &&
        permissionPressed &&
        targetVisible &&
        draftDisablesPrepare &&
        clearedDraftEnablesPrepare &&
        selectionBoundRequest &&
        receiptShowsSelection &&
        onlyConfirmationBodyOk &&
        anyFileSelectionOk &&
        anyFileRequestOk &&
        anyConfirmationBodyOk &&
        passedCheckAgainOk &&
        pendingStatusLabel.includes("判定待ち") &&
        pendingLiveColorsOk &&
        pendingStateField === "verdict_pending" &&
        pendingSingleButton &&
        pendingCheckAgainEnabled &&
        pendingCheckAgainBodyOk &&
        pendingMovedToDetail &&
        gateFourNoSelection &&
        gateFourConfirmationBodyOk &&
        staleClearsReceipt,
      state_before: stateBefore,
      stop_before: stopBefore,
      changed_before: changedBefore,
      out_of_target_before: outOfTargetBefore,
      single_button: singleButton,
      no_progress_or_cancel: noProgressOrCancel,
      check_again_request_ok: checkAgainRequestOk,
      state_after: stateAfter,
      stop_after: stopAfter,
      suggestion_only_request: suggestionOnlyRequest,
      permission_never_preselected: permissionNeverPreselected,
      suggestion_preselected: suggestionPreselected,
      no_receipt_before_permission: noReceiptBeforePermission,
      permission_pressed: permissionPressed,
      target_visible: targetVisible,
      draft_disables_prepare: draftDisablesPrepare,
      cleared_draft_enables_prepare: clearedDraftEnablesPrepare,
      selection_bound_request: selectionBoundRequest,
      receipt_shows_selection: receiptShowsSelection,
      only_confirmation_body_ok: onlyConfirmationBodyOk,
      any_file_selection_ok: anyFileSelectionOk,
      any_file_request_ok: anyFileRequestOk,
      any_file_confirmation_body_ok: anyConfirmationBodyOk,
      passed_check_again_ok: passedCheckAgainOk,
      pending_status_label: pendingStatusLabel,
      pending_live_colors_ok: pendingLiveColorsOk,
      pending_live_colors: pendingLiveStyle,
      pending_state_field: pendingStateField,
      pending_single_button: pendingSingleButton,
      pending_check_again_enabled: pendingCheckAgainEnabled,
      pending_check_again_body_ok: pendingCheckAgainBodyOk,
      pending_moved_to_detail: pendingMovedToDetail,
      gate_four_no_selection: gateFourNoSelection,
      gate_four_confirmation_body_ok: gateFourConfirmationBodyOk,
      stale_clears_receipt: staleClearsReceipt,
      passed_heading: passedHeading,
      passed_title: passedTitle,
      directive_requests: directiveRequests,
      confirmation_requests: confirmationRequests,
      check_again_bodies: checkAgainBodies,
    };
  } finally {
    await page.close();
  }
}

async function probeTrialResultDisplays(browser, origin, basePath) {
  const page = await browser.newPage({ viewport: { width: 1500, height: 1000 } });
  const displaySessionId = "0198b9c8-fab8-7000-8000-000000000142";
  const base = terminalSession(displaySessionId);
  const passingPayload = {
    ...base,
    gate: "gate_3",
    status: "completed",
    verdict: "full_success",
    assurance: "full",
    assurance_reason: null,
    stop_reason: "completed",
    next_action: "none",
    failure_explanation: null,
    failure_diagnostics: {
      stop_reason: null,
      release_gate_reasons: [],
      probe_findings: [
        {
          name: "profile_behavior_probe",
          status: "pass",
          reasons: [],
          evidence_path: ".commandagent/evidence/cli-probe.json",
        },
        {
          name: "browser_readiness",
          status: "passed",
          reasons: [],
          evidence_path: ".commandagent/evidence/browser-readiness.json",
        },
      ],
    },
    task_progress: { status: "unsupported", executions: [] },
    recovery_auto_run: { current: 0, used: 0, limit: 0, stop_reason: null },
    recovery_manual_run: { count: 1 },
    wall_duration_ms: 46_000,
  };
  const failingPayload = {
    ...passingPayload,
    failure_diagnostics: {
      stop_reason: null,
      release_gate_reasons: [],
      probe_findings: [
        ...passingPayload.failure_diagnostics.probe_findings,
        {
          name: "interaction_evidence",
          status: "failed",
          reasons: ["missing interaction evidence"],
          evidence_path: ".commandagent/evidence/interaction.json",
        },
      ],
    },
  };
  const probeNotRunPayload = {
    ...base,
    failure_explanation: null,
    assurance_reason: "cli_probe_not_run",
    stop_reason: "release_gate_failed",
    next_action: "repair_release_gate_failure",
    failure_diagnostics: {
      stop_reason: "release_gate_failed",
      release_gate_reasons: [],
      probe_findings: [
        {
          name: "browser_readiness",
          status: "failed",
          reasons: ["route returned 500"],
          evidence_path: ".commandagent/evidence/browser-readiness.json",
        },
      ],
    },
    task_progress: { status: "unsupported", executions: [] },
  };
  const probePartialPayload = {
    ...passingPayload,
    gate: "gate_4",
    status: "failed",
    verdict: "partial",
    assurance: "partial",
    assurance_reason: null,
    stop_reason: null,
    next_action: "none",
    failure_diagnostics: {
      stop_reason: null,
      release_gate_reasons: [],
      probe_findings: [
        {
          name: "profile_behavior_probe",
          status: "partial",
          reasons: ["partial behavior evidence"],
          evidence_path: ".commandagent/evidence/cli-probe.json",
        },
      ],
    },
  };
  const probeStaticPayload = {
    ...probePartialPayload,
    verdict: "static",
    assurance: "static",
    failure_diagnostics: {
      stop_reason: null,
      release_gate_reasons: [],
      probe_findings: [
        {
          name: "profile_behavior_probe",
          status: "static",
          reasons: ["static behavior evidence"],
          evidence_path: ".commandagent/evidence/cli-probe.json",
        },
      ],
    },
  };
  const previousPlanNotice = {
    ja: "この Recovery Plan は前回の実行で記録されたものです。",
    en: "This Recovery Plan was recorded by a previous execution, not the current execution interval.",
  };
  const previousRunRecoveryPlan = (runnable) => ({
    runnable,
    path: bounded(".commandagent/plans/recovery.yaml"),
    from_previous_run: true,
    previous_run_notice: previousPlanNotice,
  });
  const forceStoppedRecoveryPayload = {
    ...base,
    gate: "gate_4",
    status: "interrupted",
    verdict: null,
    assurance: null,
    assurance_reason: null,
    stop_reason: "GUI stop grace period expired; the delegated process group was forcibly terminated",
    next_action: null,
    failure_diagnostics: { stop_reason: null, release_gate_reasons: [], probe_findings: [] },
    failure_explanation: failureExplanationWithCurrentCause(
      "GUI stop grace period expired; the delegated process group was forcibly terminated",
      "interrupted",
    ),
    recovery_plan: previousRunRecoveryPlan(true),
  };
  const noNewPlanFailurePayload = {
    ...base,
    gate: "gate_4",
    status: "failed",
    verdict: "incomplete",
    assurance: "partial",
    assurance_reason: null,
    stop_reason: "recovery attempt failed",
    next_action: "fix_command_failure",
    failure_diagnostics: {
      stop_reason: "recovery attempt failed",
      release_gate_reasons: [],
      probe_findings: [],
    },
    failure_explanation: failureExplanationWithCurrentCause(
      "recovery attempt failed",
      "verification",
    ),
    recovery_plan: previousRunRecoveryPlan(true),
  };
  const refusedExplanation = supportedFailureExplanation();
  const refusedRecoveryPayload = {
    ...base,
    failure_explanation: {
      ...refusedExplanation,
      recovery: {
        ...refusedExplanation.recovery,
        recovery_plan_path: bounded(".commandagent/plans/recovery.yaml"),
        resolution: {
          ...refusedExplanation.recovery.resolution,
          treatment_promotion_status: "not_attempted",
          treatment_rejection_reason: null,
          control_retained: false,
          effective_artifact_source: "control",
        },
      },
    },
    recovery_plan: {
      runnable: false,
      path: bounded(".commandagent/plans/recovery.yaml"),
      from_previous_run: false,
      previous_run_notice: null,
    },
  };
  const successfulStaticPreviousPlanPayload = {
    ...base,
    gate: "gate_4",
    status: "completed",
    verdict: "static",
    assurance: "static",
    assurance_reason: null,
    stop_reason: "completed",
    next_action: "none",
    failure_diagnostics: {
      stop_reason: null,
      release_gate_reasons: [],
      probe_findings: [],
    },
    failure_explanation: null,
    recovery_plan: {
      runnable: false,
      path: bounded(".commandagent/plans/recovery.yaml"),
      from_previous_run: true,
      previous_run_notice: previousPlanNotice,
    },
  };
  let payload = passingPayload;
  try {
    await page.route("**/api/**", async (route) => {
      const request = route.request();
      const pathname = new URL(request.url()).pathname;
      const method = request.method();
      if (pathname.endsWith("/api/runtime-status") && method === "GET") {
        await json(route, 200, {
          trial_available: true,
          trial_token_auth_enabled: false,
          session: null,
        });
      } else if (pathname.endsWith("/api/trial-options") && method === "GET") {
        await json(route, 200, syntheticOptions());
      } else if (pathname.endsWith(`/api/sessions/${displaySessionId}`) && method === "GET") {
        await json(route, 200, payload);
      } else if (
        pathname.endsWith(`/api/sessions/${displaySessionId}/paths`) &&
        method === "GET"
      ) {
        await json(route, 200, sessionPaths(displaySessionId, "available"));
      } else if (
        pathname.endsWith(`/api/sessions/${displaySessionId}/artifacts`) &&
        method === "GET"
      ) {
        await json(route, 200, []);
      } else {
        await json(route, 404, {
          error: `unexpected result display API: ${method} ${pathname}`,
        });
      }
    });

    const prefix = displayBasePath(basePath);
    const detailUrl = new URL(
      `${prefix}try/history/detail/?session=${displaySessionId}`,
      origin,
    ).href;
    await page.goto(detailUrl, { waitUntil: "networkidle" });
    await page.locator("[data-testid='terminal-gate']").waitFor();
    const verification = page.locator("[data-testid='terminal-verification-results']");
    await verification.waitFor();
    const passingState = await verification.evaluate((node) => ({
      mode: node.getAttribute("data-mode"),
      outcome: node.getAttribute("data-outcome"),
      background: getComputedStyle(node).backgroundColor,
      heading_color: getComputedStyle(node.querySelector("h3")).color,
      statuses: Array.from(node.querySelectorAll("li")).map((item) =>
        item.getAttribute("data-status")
      ),
    }));
    const manualRecovery = page.locator("[data-testid='trial-run-identity-recovery-manual']");
    const automaticRecovery = page.locator("[data-testid='trial-run-identity-recovery-status']");
    const manualRecoveryApart =
      (await manualRecovery.innerText()).includes("1 回") &&
      (await automaticRecovery.innerText()).includes("現在 0 回目") &&
      (await page.locator("[data-testid='trial-run-identity'] > div").count()) >= 2;

    payload = failingPayload;
    await page.reload({ waitUntil: "networkidle" });
    await page.locator("[data-testid='terminal-gate']").waitFor();
    const failingVerification = page.locator("[data-testid='terminal-verification-results']");
    await failingVerification.waitFor();
    const failingState = await failingVerification.evaluate((node) => ({
      mode: node.getAttribute("data-mode"),
      outcome: node.getAttribute("data-outcome"),
      background: getComputedStyle(node).backgroundColor,
      heading_color: getComputedStyle(node.querySelector("h3")).color,
      statuses: Array.from(node.querySelectorAll("li")).map((item) =>
        item.getAttribute("data-status")
      ),
    }));
    const verificationColours =
      passingState.mode === "verification" &&
      passingState.outcome === "success" &&
      passingState.statuses.length === 2 &&
      passingState.statuses.every((status) => status === "success") &&
      failingState.mode === "verification" &&
      failingState.outcome === "failure" &&
      failingState.statuses.includes("success") &&
      failingState.statuses.includes("failure") &&
      passingState.background !== failingState.background &&
      passingState.heading_color !== failingState.heading_color;

    payload = probeNotRunPayload;
    await page.reload({ waitUntil: "networkidle" });
    await page.locator("[data-testid='terminal-gate']").waitFor();
    const notRunAssurance = await page
      .locator("[data-testid='terminal-assurance-summary']")
      .innerText();
    const notRunTextKept = notRunAssurance.includes(
      "独立した CLI 動作プローブは実行されていません。",
    );

    payload = probePartialPayload;
    await page.reload({ waitUntil: "networkidle" });
    await page.locator("[data-testid='terminal-gate']").waitFor();
    const partialAssurance = await page
      .locator("[data-testid='terminal-assurance-summary']")
      .innerText();
    const partialWordingKept =
      partialAssurance.includes("必要な実行証跡の一部だけが記録されています。") &&
      !partialAssurance.includes("実行され、失敗しました");

    payload = probeStaticPayload;
    await page.reload({ waitUntil: "networkidle" });
    await page.locator("[data-testid='terminal-gate']").waitFor();
    const staticAssurance = await page
      .locator("[data-testid='terminal-assurance-summary']")
      .innerText();
    const staticWordingKept =
      staticAssurance.includes("実行検証は完了しておらず、静的な証跡だけが記録されています。") &&
      !staticAssurance.includes("実行され、失敗しました");

    payload = forceStoppedRecoveryPayload;
    await page.reload({ waitUntil: "networkidle" });
    await page.locator("[data-testid='terminal-gate']").waitFor();
    const forceStoppedCard = page.locator("[data-testid='terminal-failure-explanation']");
    await forceStoppedCard.waitFor();
    const forceStoppedButton = forceStoppedCard.locator("[data-testid='propose-recovery-run']");
    const forceStoppedRecoveryButton =
      (await forceStoppedButton.count()) === 1 &&
      (await forceStoppedButton.isVisible()) &&
      !(await forceStoppedButton.isDisabled());
    const forceStoppedNoticeNode = page.locator("[data-testid='recovery-plan-previous-run']");
    const forceStoppedNotice = (await forceStoppedNoticeNode.count()) === 1
      ? await forceStoppedNoticeNode.innerText()
      : "";
    const forceStoppedRecoveryNotice =
      forceStoppedNotice.includes(previousPlanNotice.ja) &&
      forceStoppedNotice.includes(previousPlanNotice.en);

    payload = noNewPlanFailurePayload;
    await page.reload({ waitUntil: "networkidle" });
    await page.locator("[data-testid='terminal-gate']").waitFor();
    const noNewPlanCard = page.locator("[data-testid='terminal-failure-explanation']");
    await noNewPlanCard.waitFor();
    const noNewPlanButton = noNewPlanCard.locator("[data-testid='propose-recovery-run']");
    const noNewPlanRecoveryButton =
      (await noNewPlanButton.count()) === 1 &&
      (await noNewPlanButton.isVisible()) &&
      !(await noNewPlanButton.isDisabled());
    const noNewPlanPrimary = await noNewPlanCard
      .locator("[data-testid='failure-primary-summary']")
      .innerText();
    const noNewPlanNoticeNode = page.locator("[data-testid='recovery-plan-previous-run']");
    const noNewPlanNotice = (await noNewPlanNoticeNode.count()) === 1
      ? await noNewPlanNoticeNode.innerText()
      : "";
    const noNewPlanRecoveryNotice = !noNewPlanPrimary.includes("initial failure cause") &&
      noNewPlanNotice.includes(previousPlanNotice.ja) &&
      noNewPlanNotice.includes(previousPlanNotice.en);

    payload = refusedRecoveryPayload;
    await page.reload({ waitUntil: "networkidle" });
    await page.locator("[data-testid='terminal-gate']").waitFor();
    const refusedCard = page.locator("[data-testid='terminal-failure-explanation']");
    await refusedCard.waitFor();
    const refusedButton = refusedCard.locator("[data-testid='propose-recovery-run']");
    const refusedRecoveryButtonDisabled =
      (await refusedButton.count()) === 1 && (await refusedButton.isDisabled());
    const refusedOpenButton = refusedCard.locator("[data-testid='open-recovery-plan']");
    const refusedOpenButtonVisible =
      (await refusedOpenButton.count()) === 1 && (await refusedOpenButton.isVisible());

    payload = successfulStaticPreviousPlanPayload;
    await page.reload({ waitUntil: "networkidle" });
    await page.locator("[data-testid='terminal-gate']").waitFor();
    const successfulStaticNoFailureCard =
      (await page.locator("[data-testid='terminal-failure-explanation']").count()) === 0 &&
      (await page.locator("[data-testid='terminal-failure-diagnostics']").count()) === 0;

    return {
      verification_passing_state: passingState,
      verification_failing_state: failingState,
      verification_colours: verificationColours,
      manual_recovery_apart: manualRecoveryApart,
      not_run_text_kept: notRunTextKept,
      partial_wording_kept: partialWordingKept,
      static_wording_kept: staticWordingKept,
      force_stopped_recovery_button: forceStoppedRecoveryButton,
      force_stopped_recovery_notice: forceStoppedRecoveryNotice,
      no_new_plan_recovery_button: noNewPlanRecoveryButton,
      no_new_plan_recovery_notice: noNewPlanRecoveryNotice,
      refused_recovery_button_disabled: refusedRecoveryButtonDisabled,
      refused_open_button_visible: refusedOpenButtonVisible,
      successful_static_no_failure_card: successfulStaticNoFailureCard,
      ok:
        verificationColours &&
        manualRecoveryApart &&
        notRunTextKept &&
        partialWordingKept &&
        staticWordingKept &&
        forceStoppedRecoveryButton &&
        forceStoppedRecoveryNotice &&
        noNewPlanRecoveryButton &&
        noNewPlanRecoveryNotice &&
        refusedRecoveryButtonDisabled &&
        refusedOpenButtonVisible &&
        successfulStaticNoFailureCard,
    };
  } finally {
    await page.close();
  }
}

async function probeAuthDisabledSessionPaths(browser, origin, basePath) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  const pathRequests = [];
  try {
    await page.route("**/api/**", async (route) => {
      const request = route.request();
      const pathname = new URL(request.url()).pathname;
      const method = request.method();
      if (pathname.endsWith("/api/runtime-status") && method === "GET") {
        await json(route, 200, {
          trial_available: true,
          trial_token_auth_enabled: false,
          session: null,
        });
        return;
      }
      if (pathname.endsWith(`/api/sessions/${existingSessionId}`) && method === "GET") {
        await json(route, 200, terminalSession(existingSessionId));
        return;
      }
      if (
        pathname.endsWith(`/api/sessions/${existingSessionId}/paths`) &&
        method === "GET"
      ) {
        pathRequests.push({
          authorization: request.headers()["x-commandagent-trial-authorization"],
          method,
          pathname,
        });
        await json(route, 200, sessionPaths(existingSessionId));
        return;
      }
      if (
        pathname.endsWith(`/api/sessions/${existingSessionId}/artifacts`) &&
        method === "GET"
      ) {
        await json(route, 200, []);
        return;
      }
      if (pathname.endsWith("/api/sessions") && method === "GET") {
        await json(route, 200, { sessions: [], lease: { status: "idle" } });
        return;
      }
      await json(route, 404, {
        error: `unexpected auth-disabled API: ${method} ${pathname}`,
      });
    });

    const prefix = displayBasePath(basePath);
    await page.goto(
      new URL(`${prefix}try/history/detail/?session=${existingSessionId}`, origin).href,
      { waitUntil: "networkidle" },
    );
    const paths = page.locator("[data-testid='trial-session-paths'][data-state='available']");
    await paths.waitFor();
    const workingDirectory = await page
      .locator("[data-testid='trial-working-directory-path']")
      .innerText();
    const noAuthPrompt =
      (await page.locator("[data-testid='trial-session-auth-required']").count()) === 0;
    const unauthenticatedGetOnly =
      pathRequests.length === 1 &&
      pathRequests.every(
        (request) => request.method === "GET" && request.authorization === undefined,
      );
    const visible = workingDirectory === sessionPaths(existingSessionId).working_directory.path;
    return {
      no_auth_prompt: noAuthPrompt,
      path_requests: pathRequests,
      unauthenticated_get_only: unauthenticatedGetOnly,
      visible,
      working_directory: workingDirectory,
      ok: noAuthPrompt && unauthenticatedGetOnly && visible,
    };
  } finally {
    await page.close();
  }
}

async function probeRouteOwnership(browser, origin, basePath) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  const requests = [];
  let legacyTerminal = false;
  try {
    await page.route("**/api/**", async (route) => {
      const request = route.request();
      const pathname = new URL(request.url()).pathname;
      const method = request.method();
      if (pathname.endsWith("/api/runtime-status") && method === "GET") {
        await json(route, 200, {
          trial_available: true,
          trial_token_auth_enabled: true,
          session: null,
        });
        return;
      }
      if (pathname.endsWith("/api/trial-options") && method === "GET") {
        await json(route, 200, syntheticOptions());
        return;
      }
      if (pathname.endsWith("/api/pack-options") && method === "GET") {
        await json(route, 200, { packs: [] });
        return;
      }
      if (pathname.endsWith("/api/sessions") && method === "GET") {
        await json(route, 200, { sessions: [], lease: { status: "idle" } });
        return;
      }
      if (pathname.endsWith(`/api/sessions/${existingSessionId}`) && method === "GET") {
        requests.push({ method, pathname });
        await json(
          route,
          200,
          legacyTerminal
            ? legacyTerminalSession(existingSessionId)
            : runningSession(existingSessionId),
        );
        return;
      }
      if (
        pathname.endsWith(`/api/sessions/${existingSessionId}/paths`) &&
        method === "GET"
      ) {
        requests.push({ method, pathname });
        await json(route, 200, sessionPaths(existingSessionId));
        return;
      }
      if (
        pathname.endsWith(`/api/sessions/${existingSessionId}/artifacts`) &&
        method === "GET"
      ) {
        requests.push({ method, pathname });
        await json(route, 200, []);
        return;
      }
      await json(route, 404, { error: `unexpected route ownership API: ${method} ${pathname}` });
    });

    const prefix = displayBasePath(basePath);
    const routes = [
      { path: "try/", title: "トライアル実行指示 | CommandAgent", heading: "トライアル実行指示", active: "compose" },
      { path: "try/status/", title: "トライアル実行状況", heading: "トライアル実行状況", active: "status" },
      { path: "try/history/", title: "トライアル実行履歴", heading: "トライアル実行履歴", active: "history" },
      { path: "try/history/detail/", title: "トライアル実行結果詳細", heading: "トライアル実行結果詳細", active: "detail" },
    ];
    const states = [];
    for (const expected of routes) {
      const response = await page.goto(new URL(`${prefix}${expected.path}`, origin).href, {
        waitUntil: "networkidle",
      });
      const title = await page.title();
      const heading = await page.locator(".page-intro h1").innerText();
      const active = await page
        .locator("[data-testid='trial-page-nav'] [aria-current='page']")
        .getAttribute("data-testid");
      states.push({
        ...expected,
        http_status: response?.status() ?? null,
        observed_title: title,
        observed_heading: heading,
        observed_active: active,
        ok:
          response?.status() === 200 &&
          title === expected.title &&
          heading === expected.heading &&
          active === `trial-page-nav-${expected.active}`,
      });
    }

    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto(new URL(`${prefix}try/history/`, origin).href, { waitUntil: "networkidle" });
    const mobileFits = await page.evaluate(
      () => document.documentElement.scrollWidth <= window.innerWidth,
    );

    await page.goto(new URL(`${prefix}try/`, origin).href, { waitUntil: "networkidle" });
    await page.locator("[data-testid='trial-token']").fill(trialToken);
    const legacyRunning = new URL(`${prefix}try/`, origin);
    legacyRunning.searchParams.set("session", existingSessionId);
    await page.goto(legacyRunning.href, { waitUntil: "networkidle" });
    await page.locator("[data-testid='session-progress']").waitFor();
    const legacyRunningUrl = new URL(page.url());
    const legacyRunningToStatus =
      legacyRunningUrl.pathname === new URL(`${prefix}try/status/`, origin).pathname &&
      legacyRunningUrl.searchParams.get("session") === existingSessionId;

    legacyTerminal = true;
    const legacyTerminalUrl = new URL(`${prefix}try/`, origin);
    legacyTerminalUrl.searchParams.set("session", existingSessionId);
    await page.goto(legacyTerminalUrl.href, { waitUntil: "networkidle" });
    await page.locator("[data-testid='terminal-gate']").waitFor();
    const legacyTaskUnsupported =
      (await page.locator("[data-testid='task-progress-unsupported']").count()) === 1 &&
      (await page.locator("[data-testid='task-progress-unsupported']").innerText()).includes(
        "不正確な成功件数は表示しません",
      );
    const legacyFailureFallback =
      (await page.locator(
        "[data-testid='terminal-failure-explanation'][data-projection-status='fallback'][data-category='unknown']",
      ).count()) === 1;
    const redirectedTerminalUrl = new URL(page.url());
    const legacyTerminalToDetail =
      redirectedTerminalUrl.pathname ===
        new URL(`${prefix}try/history/detail/`, origin).pathname &&
      redirectedTerminalUrl.searchParams.get("session") === existingSessionId;
    const reconnectGetOnly = requests.length > 0 && requests.every(({ method }) => method === "GET");

    return {
      states,
      mobile_fits: mobileFits,
      legacy_running_to_status: legacyRunningToStatus,
      legacy_terminal_to_detail: legacyTerminalToDetail,
      legacy_task_unsupported: legacyTaskUnsupported,
      legacy_failure_fallback: legacyFailureFallback,
      reconnect_get_only: reconnectGetOnly,
      requests,
      ok:
        states.every((state) => state.ok) &&
        mobileFits &&
        legacyRunningToStatus &&
        legacyTerminalToDetail &&
        legacyTaskUnsupported &&
        legacyFailureFallback &&
        reconnectGetOnly,
    };
  } finally {
    await page.close();
  }
}

async function probeRuntimeBadgeReconnect(browser, origin, basePath) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  const requests = [];
  try {
    await page.route("**/api/**", async (route) => {
      const request = route.request();
      const pathname = new URL(request.url()).pathname;
      const method = request.method();
      if (pathname.endsWith("/api/runtime-status") && method === "GET") {
        await json(route, 200, {
          trial_available: true,
          trial_token_auth_enabled: true,
          session: { id: existingSessionId, state: "running" },
        });
        return;
      }
      if (pathname.endsWith("/api/trial-options") && method === "GET") {
        await json(route, 200, syntheticOptions());
        return;
      }
      if (pathname.endsWith("/api/trial-workspace") && method === "GET") {
        await json(route, 200, { status: "idle" });
        return;
      }
      if (pathname.endsWith(`/api/sessions/${existingSessionId}`) && method === "GET") {
        requests.push({ method, pathname });
        await json(route, 200, runningSession(existingSessionId));
        return;
      }
      if (
        pathname.endsWith(`/api/sessions/${existingSessionId}/paths`) &&
        method === "GET"
      ) {
        requests.push({ method, pathname });
        await json(route, 200, sessionPaths(existingSessionId));
        return;
      }
      if (
        pathname.endsWith(`/api/sessions/${existingSessionId}/artifacts`) &&
        method === "GET"
      ) {
        await json(route, 200, []);
        return;
      }
      await json(route, 404, { error: `unexpected runtime badge API: ${method} ${pathname}` });
    });

    const prefix = displayBasePath(basePath);
    await page.goto(new URL(`${prefix}try/`, origin).href, { waitUntil: "networkidle" });
    await page.locator("[data-testid='trial-token']").fill(trialToken);
    await page.goto(new URL(`${prefix}runs/`, origin).href, { waitUntil: "networkidle" });
    const runtimeStatus = page.locator("[data-testid='runtime-status']");
    await runtimeStatus.waitFor();
    const runtimeLink = page.locator("[data-testid='runtime-session-link']");
    assert(
      (await runtimeLink.count()) === 1,
      `running runtime badge was not linked: ${await runtimeStatus.innerText()}`,
    );
    const expectedHref = `${prefix}try/status/?session=${existingSessionId}`;
    const hrefMatches = (await runtimeLink.getAttribute("href")) === expectedHref;
    await Promise.all([
      page.waitForNavigation({ waitUntil: "domcontentloaded" }),
      runtimeLink.click(),
    ]);
    await waitFor(() => requests.length > 0, "runtime badge reconnect GET");
    await page.locator("[data-testid='session-progress']").waitFor();
    const navigated =
      new URL(page.url()).pathname === new URL(expectedHref, origin).pathname &&
      new URL(page.url()).searchParams.get("session") === existingSessionId;
    const reconnected = requests.every((request) => request.method === "GET");
    return {
      href: await runtimeLink.getAttribute("href"),
      navigated,
      reconnected,
      requests,
      ok: hrefMatches && navigated && reconnected,
    };
  } finally {
    await page.close();
  }
}

async function probeSourceMatrix(browser, origin, basePath) {
  const repositoryRun = {
    id: "repository-run-100",
    modified_epoch_seconds: 1_723_769_600,
    report_path: "workspace/management/runs/repository-run-100/acceptance.md",
    status: "completed",
    status_text: "検証済み",
    state: "pass",
  };
  const scenarios = [
    { id: "repository-only", repositoryRuns: [repositoryRun], trialSessions: [], authenticated: true },
    { id: "trial-only", repositoryRuns: [], trialSessions: [singleSegmentTerminalSummary(existingSessionId)], authenticated: true },
    { id: "both", repositoryRuns: [repositoryRun], trialSessions: [singleSegmentTerminalSummary(existingSessionId)], authenticated: true },
    { id: "trial-unauthenticated", repositoryRuns: [repositoryRun], trialSessions: [singleSegmentTerminalSummary(existingSessionId)], authenticated: false },
  ];
  const results = [];

  for (const scenario of scenarios) {
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    let indexCalls = 0;
    try {
      await page.route("**/api/**", async (route) => {
        const request = route.request();
        const pathname = new URL(request.url()).pathname;
        if (pathname.endsWith("/api/runtime-status")) {
          await json(route, 200, {
            trial_available: true,
            trial_token_auth_enabled: true,
            session: null,
          });
        } else if (pathname.endsWith("/api/trial-options")) {
          await json(route, 200, syntheticOptions());
        } else if (pathname.endsWith("/api/runs")) {
          await json(route, 200, {
            runs: scenario.repositoryRuns,
            total: scenario.repositoryRuns.length,
          });
        } else if (pathname.endsWith("/api/sessions") && request.method() === "GET") {
          indexCalls += 1;
          await json(route, 200, {
            sessions: scenario.trialSessions,
            lease: { status: "idle" },
          });
        } else {
          await json(route, 404, { error: `unexpected matrix API: ${request.method()} ${pathname}` });
        }
      });

      const prefix = displayBasePath(basePath);
      await page.goto(new URL(`${prefix}runs/`, origin).href, { waitUntil: "networkidle" });
      const repositorySource = await page.locator("[data-testid='repository-run-source']").innerText();
      const repositoryCount = await page.locator("#run-select option:not([value=''])").count();
      const repositoryEmpty = await page.locator(".run-picker").innerText();
      assertIncludes(
        repositorySource.toLowerCase(),
        "workspace/management/runs",
        `${scenario.id} repository source`,
      );

      await page.goto(new URL(`${prefix}try/history/`, origin).href, { waitUntil: "networkidle" });
      const trialSource = await page.locator("[data-testid='trial-session-index'] header").innerText();
      assertIncludes(
        trialSource.toLowerCase(),
        "実行ルート / .commandagent/runs",
        `${scenario.id} Trial source`,
      );
      if (scenario.authenticated) {
        await page.locator("[data-testid='trial-token']").fill(trialToken);
        await waitFor(() => indexCalls > 0, `${scenario.id} authenticated index load`);
      }
      const trialCount = await page.locator(".session-list li").count();
      const trialText = await page.locator("[data-testid='trial-session-index']").innerText();
      const expectedRepositoryCount = scenario.repositoryRuns.length;
      const expectedTrialCount = scenario.authenticated ? scenario.trialSessions.length : 0;
      const segmentBreakdownCount = await page.locator("[data-testid='session-segments']").count();
      const singleSegmentDisplay =
        !scenario.authenticated ||
        expectedTrialCount === 0 ||
        (segmentBreakdownCount === 0 && trialText.includes("GATE 4（要対応） / 失敗"));
      const stateOk =
        repositoryCount === expectedRepositoryCount &&
        trialCount === expectedTrialCount &&
        (expectedRepositoryCount > 0 || repositoryEmpty.includes("リポジトリ実行記録なし")) &&
        (scenario.authenticated || (indexCalls === 0 && trialText.includes("認証待ち"))) &&
        singleSegmentDisplay;
      results.push({
        id: scenario.id,
        repository_count: repositoryCount,
        trial_count: trialCount,
        trial_index_calls: indexCalls,
        single_segment_display: singleSegmentDisplay,
        state_ok: stateOk,
      });
    } finally {
      await page.close();
    }
  }

  return { scenarios: results, ok: results.every((result) => result.state_ok) };
}

async function probeResourceRevalidation(browser, origin, basePath) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  const retainedRun = repositoryRun("resource-retained", 1_723_769_600);
  const refreshedRun = repositoryRun("resource-refreshed", 1_723_769_660);
  let runs = [retainedRun];
  let runsCalls = 0;
  let failNextRuns = false;

  try {
    await page.route("**/api/runs", async (route) => {
      runsCalls += 1;
      if (failNextRuns) {
        failNextRuns = false;
        await json(route, 503, {
          code: "synthetic_resource_refresh_failed",
          error: "synthetic resource refresh failed",
        });
        return;
      }
      await json(route, 200, { runs, total: runs.length });
    });

    const prefix = displayBasePath(basePath);
    await page.goto(new URL(`${prefix}runs/`, origin).href, { waitUntil: "networkidle" });
    const retainedOption = page.locator(`#run-select option[value='${retainedRun.id}']`);
    await retainedOption.waitFor({ state: "attached" });
    const initialCalls = runsCalls;

    failNextRuns = true;
    await setDocumentVisibility(page, "hidden");
    await setDocumentVisibility(page, "visible");
    await waitFor(() => runsCalls > initialCalls, "visible resource revalidation");
    await page.locator(".run-picker [role='alert']").waitFor();
    const failureRetainedPreviousData = (await retainedOption.count()) === 1;

    runs = [refreshedRun, retainedRun];
    const beforeFocus = runsCalls;
    await page.evaluate(() => window.dispatchEvent(new Event("focus")));
    await waitFor(() => runsCalls > beforeFocus, "focused resource revalidation");
    await page
      .locator(`#run-select option[value='${refreshedRun.id}']`)
      .waitFor({ state: "attached" });
    const focusLoadedFreshData =
      (await page.locator("#run-select option:not([value=''])").count()) === 2 &&
      (await page.locator(".run-picker [role='alert']").count()) === 0;

    return {
      initial_calls: initialCalls,
      final_calls: runsCalls,
      visibility_revalidated: runsCalls > initialCalls,
      failure_retained_previous_data: failureRetainedPreviousData,
      focus_loaded_fresh_data: focusLoadedFreshData,
      ok: failureRetainedPreviousData && focusLoadedFreshData,
    };
  } finally {
    await page.close();
  }
}

function repositoryRun(id, modifiedEpochSeconds) {
  return {
    id,
    modified_epoch_seconds: modifiedEpochSeconds,
    report_path: `workspace/management/runs/${id}/acceptance.md`,
    status: "completed",
    status_text: "検証済み",
    state: "pass",
  };
}

function isRuntimeStatusRequest(request) {
  return (
    request.method() === "GET" &&
    new URL(request.url()).pathname.endsWith("/api/runtime-status")
  );
}

function syntheticOptions() {
  return {
    profiles: [{
      id: "python-cli",
      label: "Python CLI",
      description: "synthetic",
      status: "admitted",
      manifest_hash: null,
      assurance_ceiling: "full",
      base_profile: null,
    }],
    providers: [{ id: "ollama", label: "Ollama", model_hint: "synthetic-model" }],
  };
}

function syntheticProposal() {
  return {
    confirmation_required: true,
    card_hash: `sha256:${"1".repeat(64)}`,
    card_markdown: "# Synthetic live Trial history contract",
    identity: {
      request: "Synthetic live Trial history probe",
      workspace: "<execution-root>",
      profile: "python-cli",
      intent: "create",
      task_family: "cli",
      route_bases: ["smoke=synthetic"],
      contract_ref: "synthetic/session-index",
      contract_checks: ["event-driven session index"],
      band_full: 1,
      band_denominator: 1,
      band_rate: "1/1",
      band_arm: "smoke",
      band_measurement: "mocked lifecycle",
      band_source: "gui/scripts/session-index-smoke.mjs",
      full_meaning: "The smoke does not delegate a CLI process.",
      pins: {
        planner_provider: "ollama",
        planner_model: "synthetic-model",
        executor_provider: "ollama",
        executor_model: "synthetic-model",
        preset: "profile",
      },
      pack: { selection: "none" },
    },
    price: {
      duration_n: 0,
      average_duration_seconds: null,
      cost_n: 0,
      average_cost_usd: null,
      source: "未計測",
    },
  };
}

function terminalSummary(id) {
  return {
    id,
    started_epoch_seconds: 1_723_769_600,
    modified_epoch_seconds: 1_723_769_660,
    gate: "gate_4",
    status: "failed",
    profile: "python-cli",
    intent: "create",
    pack: {
      id: "cli-assist",
      version: "1.0.0",
      hash: "sha256:b1dcee70c1a0536954c25639e2d67508d8029328e414aaff030368e7fac844fd",
      source: "admitted",
      source_label: "承認済み",
    },
    segments: [
      { gate: "gate_3", status: "completed" },
      { gate: "gate_4", status: "failed" },
    ],
  };
}

function singleSegmentTerminalSummary(id) {
  return {
    ...terminalSummary(id),
    segments: [{ gate: "gate_4", status: "failed" }],
  };
}

function runningSummary(id) {
  return {
    id,
    started_epoch_seconds: 1_723_769_600,
    modified_epoch_seconds: 1_723_769_620,
    gate: "gate_2",
    status: "running",
    profile: "python-cli",
    intent: "create",
    pack: null,
    segments: [{ gate: "gate_2", status: "running" }],
  };
}

function runningSession(id) {
  return {
    ...terminalSession(id),
    process_generation: processGeneration,
    gate: "gate_2",
    status: "running",
    verdict: null,
    assurance: null,
    acceptance_sheet: null,
    section5: null,
    failure_explanation: null,
    task_progress: runningTaskProgress(),
  };
}

function terminalSession(id) {
  return {
    id,
    process_generation: null,
    started_epoch_seconds: 1_723_769_600,
    average_duration_seconds: null,
    gate: "gate_4",
    status: "failed",
    verdict: "incomplete",
    assurance: "partial",
    assurance_reason: "cli_probe_not_run",
    stop_reason: "build verification still fails after bounded repair",
    next_action: "fix_command_failure",
    failure_diagnostics: {
      stop_reason: "build verification still fails after bounded repair",
      release_gate_reasons: [],
      probe_findings: [
        {
          name: "profile_behavior_probe",
          status: "failed",
          reasons: ["unavailable pack source"],
          evidence_path: "evidence/cli-probe.json",
        },
      ],
    },
    failure_explanation: supportedFailureExplanation(),
    phases: [{
      id: "implementation",
      index: 1,
      total: 1,
      stage: "complete",
      status: "completed",
      started_at_epoch_ms: 1_723_769_600_000,
      ended_at_epoch_ms: 1_723_769_665_000,
      duration_ms: 65_000,
    }],
    wall_duration_ms: 46_000,
    total_processing_duration_ms: 65_000,
    task_progress: terminalTaskProgress(),
    event_count: 205,
    acceptance_sheet: "# Synthetic acceptance\n\nPASS",
    section5: "PASS",
    events_path: `.commandagent/runs/${id}/events.jsonl`,
    identity: syntheticProposal().identity,
    recovery_auto_run: {
      current: 0,
      used: 0,
      limit: 0,
      stop_reason: null,
    },
    recovery_manual_run: { count: 2 },
  };
}

function legacyTerminalSession(id) {
  return {
    ...terminalSession(id),
    failure_explanation: fallbackFailureExplanation(),
    task_progress: { status: "unsupported", executions: [] },
  };
}

function supportedFailureExplanation() {
  return {
    projection_status: "supported",
    category: "verification",
    location: {
      interval_index: 2,
      plan_execution_id: bounded("final-plan-execution"),
      phase: { id: bounded("build"), index: 2, total: 2 },
      step: {
        execution_id: bounded("build-step-execution"),
        id: bounded("verify-build"),
        kind: bounded("verify"),
        index: 2,
        total: 2,
      },
    },
    primary: {
      summary: bounded("build verification still fails after bounded repair"),
      failure_kind: bounded("bounded_repair_failed"),
      reason_code: bounded("bounded_repair_failed"),
    },
    evidence: {
      command: bounded("npm run build"),
      exit_code: 1,
      stdout: bounded("next build\nchecking types"),
      stderr: bounded("Type error: Property 'score' does not exist"),
      verification_status: bounded("failed"),
      acceptance_status: bounded("not_checked"),
      release_gate_status: bounded("not_applicable"),
      observations: [{
        kind: bounded("step_verify_failure"),
        status: bounded("failed"),
        detail: bounded("synthetic verification failed"),
        path: null,
      }],
      observation_count: 1,
      observations_truncated: false,
      missing_paths: boundedList(["src/app/game.ts"]),
      changed_paths: boundedList(["src/app/page.tsx"]),
      evidence_paths: boundedList([]),
    },
    progress: {
      completed_phases: 1,
      total_phases: 2,
      completed_tasks: 1,
      total_tasks: 2,
      repair_attempts: 2,
      workspace_state: "available",
      partial_artifact_state: "observed",
    },
    recovery: {
      next_action_code: bounded("fix_command_failure"),
      explanation: bounded("Use the saved bounded recovery handoff after review."),
      viable_actions: boundedList(["edit_source_artifact", "rerun_verification"]),
      repair_prompt_path: bounded(".anvil/repairs/repair-build.md"),
      recovery_plan_path: bounded(".anvil/plans/recovery-build.yaml"),
      suggested_command: bounded(
        "/ultra-plan-run --profile python-cli \"$(cat .anvil/repairs/repair-build.md)\"",
      ),
      suggested_yaml_command: bounded(
        "/run-ultra-plan .anvil/plans/recovery-build.yaml",
      ),
      continuation_eligible: true,
      continuation_reason: bounded("structured_recovery_available"),
      resolution: {
        control_final_acceptance_status: bounded("incomplete"),
        treatment_final_acceptance_status: bounded("full_success"),
        treatment_promotion_status: "rejected",
        treatment_rejection_reason: bounded("no_registered_post_recovery_observation"),
        control_retained: true,
        effective_artifact_source: "control",
      },
    },
    technical: { machine_codes: boundedList(["bounded_repair_failed"]) },
  };
}

function fallbackFailureExplanation() {
  const explanation = supportedFailureExplanation();
  return {
    ...explanation,
    projection_status: "fallback",
    category: "unknown",
    location: {
      interval_index: 1,
      plan_execution_id: null,
      phase: null,
      step: null,
    },
    recovery: {
      ...explanation.recovery,
      viable_actions: boundedList([]),
      repair_prompt_path: null,
      recovery_plan_path: null,
      suggested_command: null,
      suggested_yaml_command: null,
      continuation_eligible: false,
      continuation_reason: bounded("no_structured_recovery"),
    },
  };
}

function failureExplanationWithCurrentCause(summary, category) {
  const explanation = fallbackFailureExplanation();
  return {
    ...explanation,
    category,
    primary: {
      ...explanation.primary,
      summary: bounded(summary),
      failure_kind: null,
      reason_code: null,
    },
    recovery: {
      ...explanation.recovery,
      recovery_plan_path: null,
      repair_prompt_path: null,
      suggested_command: null,
      suggested_yaml_command: null,
      viable_actions: boundedList([]),
      continuation_eligible: false,
      continuation_reason: bounded("no_structured_recovery"),
      resolution: {
        ...explanation.recovery.resolution,
        treatment_promotion_status: "not_attempted",
        treatment_rejection_reason: null,
        control_retained: false,
        effective_artifact_source: "control",
      },
    },
  };
}

function bounded(value) {
  return { value, truncated: false };
}

function boundedList(values) {
  return {
    items: values.map(bounded),
    total_count: values.length,
    truncated: false,
  };
}

function runningTaskProgress() {
  return {
    status: "supported",
    executions: [{
      execution_index: 1,
      plan_execution_id: "live-plan-execution",
      mode: "ultra-plan",
      phase_id: "implementation",
      total_steps: 100,
      tasks: Array.from({ length: 100 }, (_, index) =>
        taskStatus({
          executionId: `live-step-${index + 1}`,
          index: index + 1,
          status: index === 99 ? "running" : "completed",
          total: 100,
        })),
    }],
  };
}

function terminalTaskProgress() {
  const statuses = ["completed", "short_circuited", "failed", "interrupted"];
  return {
    status: "supported",
    executions: [
      {
        execution_index: 1,
        plan_execution_id: "initial-plan-execution",
        mode: "ultra-plan",
        phase_id: "implementation",
        total_steps: 100,
        tasks: Array.from({ length: 100 }, (_, index) =>
          taskStatus({
            executionId: `terminal-step-${index + 1}`,
            id: index === 0 ? "same-step" : `task-${index + 1}`,
            index: index + 1,
            status: statuses[index] ?? "completed",
            total: 100,
          })),
      },
      {
        execution_index: 2,
        plan_execution_id: "continuation-plan-execution",
        mode: "ultra-plan",
        phase_id: "follow-up",
        total_steps: 1,
        tasks: [taskStatus({
          executionId: "continuation-step-1",
          id: "same-step",
          index: 1,
          status: "short_circuited",
          total: 1,
        })],
      },
    ],
  };
}

function taskStatus({ executionId, id, index, status, total }) {
  const failed = status === "failed";
  const interrupted = status === "interrupted";
  const running = status === "running";
  const shortCircuited = status === "short_circuited";
  return {
    step_execution_id: executionId,
    step_index: index,
    total_steps: total,
    step_id: id ?? `task-${index}`,
    step_kind: index % 2 === 0 ? "verify" : "implement",
    status,
    outcome: running
      ? null
      : failed
        ? "verification_failed"
        : interrupted
          ? "interrupted"
          : shortCircuited
            ? "short_circuited"
            : "completed",
    verification_status: running
      ? null
      : failed
        ? "failed"
        : interrupted
          ? "not_run"
          : "passed",
    verification_failure_count: failed ? 1 : 0,
    verification_failures: failed ? ["synthetic check failed"] : [],
    verification_failures_truncated: false,
    changed_path_count: failed ? 1 : 0,
    changed_paths: failed ? ["src/synthetic.rs"] : [],
    changed_paths_truncated: false,
    repair_attempts: failed ? 2 : 0,
    failure_summary: failed ? "synthetic verification failed" : interrupted ? "interrupted by user" : null,
  };
}

function sessionPaths(id, state = "available") {
  return {
    id,
    working_directory: {
      path: `/private/tmp/commandagent-gui-trial/sessions/${id}`,
      state,
    },
    run_records: {
      directory: `/private/tmp/commandagent-gui-trial/.anvil/runs/${id}`,
      events: `/private/tmp/commandagent-gui-trial/.anvil/runs/${id}/events.jsonl`,
      summary: `/private/tmp/commandagent-gui-trial/.anvil/runs/${id}/summary.md`,
    },
  };
}

async function json(route, status, body) {
  await route.fulfill({ contentType: "application/json", status, body: JSON.stringify(body) });
}

async function startServer(basePath, executionRoot) {
  const child = spawn(
    "cargo",
    [
      "run",
      "--features",
      "gui",
      "--bin",
      "gui_server",
      "--",
      "--port",
      "0",
      "--base-path",
      basePath,
      "--static-dir",
      join(guiRoot, "out"),
      "--repository-root",
      repositoryRoot,
      "--execution-root",
      executionRoot,
      "--trial-token-auth",
      "on",
      "--commandagent-bin",
      process.execPath,
    ],
    {
      cwd: repositoryRoot,
      env: { ...process.env, GUI_TRIAL_TOKEN: trialToken },
      stdio: ["ignore", "pipe", "pipe"],
    },
  );
  let diagnostics = "";
  child.stderr.setEncoding("utf8");
  child.stderr.on("data", (chunk) => {
    diagnostics = `${diagnostics}${chunk}`.slice(-12_000);
  });
  child.stdout.setEncoding("utf8");
  const origin = await new Promise((resolveOrigin, reject) => {
    const timer = setTimeout(() => {
      child.kill("SIGTERM");
      reject(new Error(`GUI server start timed out\n${diagnostics}`));
    }, 60_000);
    child.stdout.on("data", (chunk) => {
      const match = chunk.match(/listening on (http:\/\/127\.0\.0\.1:\d+)/);
      if (match !== null) {
        clearTimeout(timer);
        resolveOrigin(match[1]);
      }
    });
    child.once("exit", (code) => {
      clearTimeout(timer);
      reject(new Error(`GUI server exited with ${code}\n${diagnostics}`));
    });
  });
  return { origin, stop: () => child.kill("SIGTERM") };
}

async function runChecked(command, arguments_, cwd, env) {
  await new Promise((resolveRun, reject) => {
    const child = spawn(command, arguments_, { cwd, env, stdio: "inherit" });
    child.once("exit", (code) => {
      if (code === 0) resolveRun();
      else reject(new Error(`${command} exited with ${code}`));
    });
  });
}

// --- opened-document timeout recorder:start ---
const OPENED_DOCUMENT_WAIT_TIMEOUT_MS = 30_000;
const RECORDER_EVALUATE_TIMEOUT_MS = 3_000;

async function installOpenedDocumentRecorder(page) {
  await page.addInitScript(recordFocusScrollEvents);
}

function recordFocusScrollEvents() {
  if (window.__commandagentSessionIndexSmokeRecorder !== undefined) return;
  const state = { entries: [], dropped: 0, sequence: 0, maxEntries: 400 };
  window.__commandagentSessionIndexSmokeRecorder = state;
  const describeTarget = (target) => {
    if (target && target.nodeType === 1) {
      return {
        tag: typeof target.tagName === "string" ? target.tagName.toLowerCase() : null,
        testid: typeof target.getAttribute === "function"
          ? target.getAttribute("data-testid")
          : null,
      };
    }
    if (target === document) return { tag: "#document", testid: null };
    if (target === window) return { tag: "#window", testid: null };
    return { tag: null, testid: null };
  };
  const pushEntry = (entry) => {
    state.sequence += 1;
    entry.sequence = state.sequence;
    if (state.entries.length >= state.maxEntries) {
      state.entries.shift();
      state.dropped += 1;
    }
    state.entries.push(entry);
    return entry;
  };
  const recordFocus = (type) => (event) => {
    const target = describeTarget(event.target);
    pushEntry({ type, at: Date.now(), tag: target.tag, testid: target.testid });
  };
  document.addEventListener("focusin", recordFocus("focusin"), true);
  document.addEventListener("focusout", recordFocus("focusout"), true);
  window.addEventListener("scroll", (event) => {
    const now = Date.now();
    const target = describeTarget(event.target);
    const last = state.entries[state.entries.length - 1];
    if (
      last !== undefined && last.type === "scroll" && last.tag === target.tag &&
      last.testid === target.testid
    ) {
      last.count += 1;
      last.last_at = now;
      last.scroll_y = window.scrollY;
      return;
    }
    pushEntry({
      type: "scroll",
      at: now,
      first_at: now,
      last_at: now,
      tag: target.tag,
      testid: target.testid,
      scroll_y: window.scrollY,
      count: 1,
    });
  }, { capture: true, passive: true });
}

async function markOpenedDocumentWaitStart(page, label) {
  try {
    await withRecorderTimeout(
      page.evaluate((waitLabel) => {
        const state = window.__commandagentSessionIndexSmokeRecorder;
        if (state === undefined) return false;
        state.sequence += 1;
        const entry = {
          type: "wait_marker",
          label: waitLabel,
          at: Date.now(),
          sequence: state.sequence,
        };
        if (state.entries.length >= state.maxEntries) {
          state.entries.shift();
          state.dropped += 1;
        }
        state.entries.push(entry);
        return true;
      }, label),
      RECORDER_EVALUATE_TIMEOUT_MS,
      "wait-start marker",
    );
  } catch (error) {
    console.error(JSON.stringify({
      event: "opened_document_wait_marker_failed",
      label,
      error_name: error?.name ?? "Error",
    }));
  }
}

async function waitForOpenedDocument(page, label, predicate) {
  await markOpenedDocumentWaitStart(page, label);
  try {
    await page.waitForFunction(predicate, undefined, {
      timeout: OPENED_DOCUMENT_WAIT_TIMEOUT_MS,
    });
  } catch (error) {
    const timedOut =
      error?.name === "TimeoutError" || /Timeout/i.test(String(error?.message ?? ""));
    if (timedOut) {
      try {
        await recordOpenedDocumentTimeout(page, label);
      } catch (recorderError) {
        console.error(JSON.stringify({
          event: "opened_document_wait_recording_failed",
          label,
          error_name: recorderError?.name ?? "Error",
        }));
      }
    }
    throw error;
  }
}

async function recordOpenedDocumentTimeout(page, label) {
  let record;
  try {
    const diagnostics = await withRecorderTimeout(
      page.evaluate(readOpenedDocumentDiagnostics),
      RECORDER_EVALUATE_TIMEOUT_MS,
      "timeout diagnostics",
    );
    record = buildOpenedDocumentTimeoutRecord(label, diagnostics, null);
  } catch (error) {
    record = buildOpenedDocumentTimeoutRecord(label, null, error);
  }
  console.error(JSON.stringify(record));
}

function readOpenedDocumentDiagnostics() {
  const viewer = document.querySelector("[data-testid='trial-file-viewer']");
  const announcement = document.querySelector(
    "[data-testid='trial-document-open-announcement']",
  );
  const bounds = viewer?.getBoundingClientRect();
  const viewerFocused = viewer !== null && document.activeElement === viewer;
  const announcementContainsOpened =
    announcement?.textContent?.includes("文書を開きました") === true;
  const viewerAtLeastPartlyInWindow =
    bounds !== undefined && bounds.bottom > 0 && bounds.top < window.innerHeight;
  const active = document.activeElement;
  const focusedElement =
    active !== null && active !== undefined && active.nodeType === 1
      ? {
          tag: typeof active.tagName === "string" ? active.tagName.toLowerCase() : null,
          testid: typeof active.getAttribute === "function"
            ? active.getAttribute("data-testid")
            : null,
        }
      : null;
  const viewerRect =
    bounds !== undefined
      ? {
          top: bounds.top,
          right: bounds.right,
          bottom: bounds.bottom,
          left: bounds.left,
          width: bounds.width,
          height: bounds.height,
        }
      : null;
  const recorder = window.__commandagentSessionIndexSmokeRecorder;
  const eventsAvailable = recorder !== undefined && Array.isArray(recorder.entries);
  return {
    conditions: {
      viewer_focused: viewerFocused,
      announcement_contains_opened: announcementContainsOpened,
      viewer_at_least_partly_in_window: viewerAtLeastPartlyInWindow,
      all_three_held_at_record_time:
        viewerFocused && announcementContainsOpened && viewerAtLeastPartlyInWindow,
    },
    viewer_present: viewer !== null,
    focused_element: focusedElement,
    viewer_rect: viewerRect,
    window_inner_height: window.innerHeight,
    scroll_y: window.scrollY,
    recorded_at: Date.now(),
    events: eventsAvailable ? recorder.entries : [],
    events_dropped: eventsAvailable ? recorder.dropped : null,
    events_available: eventsAvailable,
  };
}

function buildOpenedDocumentTimeoutRecord(label, diagnostics, recorderError) {
  const record = {
    event: "opened_document_wait_timeout",
    label,
    recorded_at: Date.now(),
  };
  const hasConditions =
    diagnostics !== null && typeof diagnostics === "object" &&
    diagnostics.conditions !== null && typeof diagnostics.conditions === "object";
  if (!hasConditions) {
    return {
      ...record,
      conditions: null,
      missing_conditions: null,
      viewer_present: null,
      focused_element: null,
      viewer_rect: null,
      window_inner_height: null,
      scroll_y: null,
      events: [],
      events_dropped: null,
      events_available: false,
      recorder_error: recorderError === null
        ? null
        : {
            name: recorderError?.name ?? "Error",
            message: String(recorderError?.message ?? recorderError).slice(0, 300),
          },
    };
  }
  const conditions = {
    viewer_focused: diagnostics.conditions.viewer_focused === true,
    announcement_contains_opened:
      diagnostics.conditions.announcement_contains_opened === true,
    viewer_at_least_partly_in_window:
      diagnostics.conditions.viewer_at_least_partly_in_window === true,
    all_three_held_at_record_time:
      diagnostics.conditions.all_three_held_at_record_time === true,
  };
  const missingConditions = [];
  if (!conditions.viewer_focused) missingConditions.push("viewer_focused");
  if (!conditions.announcement_contains_opened) {
    missingConditions.push("announcement_contains_opened");
  }
  if (!conditions.viewer_at_least_partly_in_window) {
    missingConditions.push("viewer_at_least_partly_in_window");
  }
  return {
    ...record,
    recorded_at: typeof diagnostics.recorded_at === "number"
      ? diagnostics.recorded_at
      : record.recorded_at,
    conditions,
    missing_conditions: missingConditions,
    viewer_present: diagnostics.viewer_present === true,
    focused_element: diagnostics.focused_element ?? null,
    viewer_rect: diagnostics.viewer_rect ?? null,
    window_inner_height: diagnostics.window_inner_height ?? null,
    scroll_y: diagnostics.scroll_y ?? null,
    events: Array.isArray(diagnostics.events) ? diagnostics.events : [],
    events_dropped: diagnostics.events_dropped ?? null,
    events_available: diagnostics.events_available === true,
  };
}

function withRecorderTimeout(promise, milliseconds, label) {
  let timer;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(
      () => reject(new Error(`${label} timed out after ${milliseconds} ms`)),
      milliseconds,
    );
  });
  return Promise.race([promise, timeout]).finally(() => clearTimeout(timer));
}
// --- opened-document timeout recorder:end ---

async function waitFor(predicate, label) {
  const deadline = Date.now() + 10_000;
  while (!predicate()) {
    if (Date.now() >= deadline) throw new Error(`${label} timed out`);
    await delay(50);
  }
}

function delay(milliseconds) {
  return new Promise((resolveDelay) => setTimeout(resolveDelay, milliseconds));
}

async function setDocumentVisibility(page, visibilityState) {
  await page.evaluate((state) => {
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => state,
    });
    document.dispatchEvent(new Event("visibilitychange"));
  }, visibilityState);
}

function assert(condition, message) {
  if (!condition) throw new Error(message);
}

function assertIncludes(value, expected, label) {
  assert(value.includes(expected), `${label} did not include ${JSON.stringify(expected)}: ${value}`);
}

function includesAll(value, expectedValues) {
  return expectedValues.every((expected) => value.includes(expected));
}

function displayBasePath(basePath) {
  return basePath === "/" ? "/" : `${basePath}/`;
}

function valueArgument(arguments_, name) {
  const index = arguments_.indexOf(name);
  return index === -1 ? null : arguments_[index + 1] ?? null;
}
