import { spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { chmod, cp, mkdir, mkdtemp, readFile, readdir, realpath, rm, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { homedir, tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { readRunEvidence } from "./run-evidence.mjs";

const scriptDirectory = dirname(fileURLToPath(import.meta.url));
const guiRoot = resolve(scriptDirectory, "..");
const repositoryRoot = resolve(guiRoot, "..");
const arguments_ = process.argv.slice(2);
const readOnly = arguments_.includes("--read-only");
const overviewOnly = arguments_.includes("--overview-only");
const wizardOnly = arguments_.includes("--wizard-only");
const gateOneOnly = arguments_.includes("--gate-one-only");
const outputDirectory = valueArgument(arguments_, "--output");
const feedbackOnly = arguments_.includes("--feedback-only");
const pollingOnly = arguments_.includes("--polling-only");
const providerOnly = arguments_.includes("--provider-only");
const commandagentBin = resolve(
  valueArgument(arguments_, "--commandagent-bin") ?? join(repositoryRoot, "target/release/commandagent"),
);
const fixtureRoot = resolve(
  valueArgument(arguments_, "--fixture") ??
    join(repositoryRoot, "tests/corpus/apps/test0725_cli_elev_003/fixtures"),
);
const runsRoot = resolve(
  valueArgument(arguments_, "--runs-root") ??
    join(repositoryRoot, "workspace", "management", "runs"),
);
const benchRoot = resolve(
  valueArgument(arguments_, "--bench-root") ??
    join(repositoryRoot, "workspace", "management", "bench"),
);
const model = valueArgument(arguments_, "--model") ?? "qwen3:8b";
const openaiCompatibleBaseUrl = "http://127.0.0.1:9/v1";
const openaiCompatibleBaseUrlNormalized = "http://127.0.0.1:9";
const openaiCompatibleKeyEnv = "ISSUE1137_GUI_SMOKE_VLLM_KEY";
const openaiCompatibleKeyValue = "issue1137-gui-smoke-openai-compatible-secret-9876543210";
const openaiCompatibleContextBudget = "31337";
const japaneseSampleGoal = "--pattern で行を絞り込む CLI コマンドを作ってください";
const ambiguousNextjsGoal =
  "・あなたが考える最高にかっこいいToDoアプリを60302ポートで起動可能なnext.jsアプリとして開発してください。";
const trialCredential = process.env.GUI_TRIAL_TOKEN ?? randomBytes(32).toString("hex");
const trialTimeoutMs = Number(valueArgument(arguments_, "--trial-timeout-ms") ?? 1_800_000);
const expectedNextjsAcmeHash = "sha256:6dab3671f1750a85830185486cf94f199b227cd4f3d4eccfe03a30742cee7ac0";
const managedPlaywrightPath =
  process.env.COMMANDAGENT_PLAYWRIGHT_PATH ??
  join(homedir(), ".anvil", "tools", "interaction-probe", "node_modules", "playwright");
const helpMapEntries = [
  {
    copy: "目標を、検証可能なコードに。",
    owner: "getting-started-gui.md#overview-landing-page",
    source: "gui/app/page.tsx",
  },
  {
    copy: "失敗を成功に見せない",
    owner: "getting-started-gui.md#safety-and-honest-results",
    source: "gui/app/page.tsx",
  },
  {
    copy: "Goal から検証済みの結果まで",
    owner: "getting-started-gui.md#goal-to-verified-result",
    source: "gui/app/page.tsx",
  },
  {
    copy: "4 つのレイヤーで安全に拡張する",
    owner: "gui-extensions.md#four-extension-layers",
    source: "gui/app/page.tsx",
  },
  {
    copy: "装飾ではなく、gui_server が返した実際の準備状態とセッションだけを表示します。",
    owner: "getting-started-gui.md#live-readiness-and-session-state",
    source: "gui/app/page.tsx",
  },
  {
    copy: "前提を確認し、サンプル目標から実行前確認、進行状況、履歴、結果へ順に進みます。",
    owner: "getting-started-gui.md#はじめに",
    source: "gui/components/getting-started.tsx",
  },
  {
    copy: "FIRST USE / はじめに",
    owner: "getting-started-gui.md#はじめに",
    source: "gui/components/getting-started.tsx",
  },
  {
    copy: "サンプル目標をトライアルに入力",
    owner: "getting-started-gui.md#first-trial-walkthrough",
    source: "gui/components/getting-started.tsx",
  },
  {
    copy: "CLI を動かす前に、目標・変更範囲・検証条件を確認する段階です。",
    owner: "getting-started-gui.md#terms-shown-in-the-app",
    source: "gui/components/getting-started.tsx",
  },
  {
    copy: "トライアルがファイルを変更できる、専用の作業ディレクトリです。",
    owner: "getting-started-gui.md#terms-shown-in-the-app",
    source: "gui/components/getting-started.tsx",
  },
  {
    copy: "目標に追加する検証知識。選択した版とハッシュが確認内容に固定されます。",
    owner: "gui-trial.md#pack-selection-and-frozen-identity",
    source: "gui/components/getting-started.tsx",
  },
  {
    copy: "Gate 1 は CLI 実行前の確認です",
    owner: "gui-trial.md#gate-1-confirm-before-execution",
    source: "gui/components/trial-compose.tsx",
  },
  {
    copy: "OpenAI-compatible (vLLM / CommandInfer) はサーバーで --openai-compatible-base-url を設定するまで選択できません。",
    owner: "getting-started-gui.md#openai-compatible-provider",
    source: "gui/components/trial-compose.tsx",
  },
  {
    copy: "実行結果と次の一手を確認してください",
    owner: "gui-trial.md#gate-34-read-the-result",
    source: "gui/components/trial-terminal.tsx",
  },
  {
    copy: "独立した CLI 動作プローブは実行されていません。",
    owner: "gui-trial.md#gate-34-read-the-result",
    source: "gui/components/trial-terminal.tsx",
  },
  {
    copy: "受入シートの詳細を表示",
    owner: "gui-trial.md#gate-34-read-the-result",
    source: "gui/components/trial-terminal.tsx",
  },
  {
    copy: "固定済みパックが見つかりません。",
    owner: "gui-extensions.md#extensions-catalog",
    source: "gui/app/assets/page.tsx",
  },
  {
    copy: "4 レイヤーと依存関係",
    owner: "gui-extensions.md#four-extension-layers",
    source: "gui/app/assets/page.tsx",
  },
  {
    copy: "安全な登録 Issue を作る",
    owner: "gui-extensions.md#layer-2-draft-profiles",
    source: "gui/app/assets/page.tsx",
  },
  {
    copy: "Contract / Suite は拡張種別ではありません",
    owner: "gui-extensions.md#contract-and-suite-references",
    source: "gui/app/assets/page.tsx",
  },
  {
    copy: "トライアルで使う",
    owner: "gui-extensions.md#extensions-catalog",
    source: "gui/app/assets/page.tsx",
  },
  {
    copy: "パック作成ウィザードを開く",
    owner: "gui-extensions.md#pack-creation-wizard",
    source: "gui/components/pack-wizard.tsx",
  },
  {
    copy: "プロファイル登録ウィザード",
    owner: "gui-extensions.md#draft-profile-registration-wizard",
    source: "gui/components/profile-wizard.tsx",
  },
  {
    copy: "確認済みのトライアルセッションはありません。",
    owner: "gui-history.md#session-rows-and-refresh",
    source: "gui/components/trial-session-index.tsx",
  },
];

if (outputDirectory === null) {
  console.error(
    "usage: npm run smoke -- --output <evidence-directory> [--read-only | --overview-only | --wizard-only | --gate-one-only | --feedback-only | --polling-only | --provider-only] [--commandagent-bin <path>] [--model <name>] [--runs-root <path>] [--bench-root <path>]",
  );
  process.exit(2);
}
if (!Number.isFinite(trialTimeoutMs) || trialTimeoutMs <= 0) {
  console.error("--trial-timeout-ms must be a positive number");
  process.exit(2);
}

const helpMapMarkdown = await readFile(join(repositoryRoot, "docs/user/gui-help-map.md"), "utf8");
const guiContract = JSON.parse(
  await readFile(join(guiRoot, "public", "commandagent-gui-contract.json"), "utf8"),
);
const helpMapChecks = await Promise.all(
  helpMapEntries.map(async (entry) => {
    const source = await readFile(join(repositoryRoot, entry.source), "utf8");
    return {
      ...entry,
      app_source_count: countOccurrences(source, entry.copy),
      map_count: countOccurrences(helpMapMarkdown, entry.copy),
      owner_present: helpMapMarkdown.includes(entry.owner),
    };
  }),
);
const helpMapOk = helpMapChecks.every(
  (entry) => entry.app_source_count >= 1 && entry.map_count === 1 && entry.owner_present,
);

await mkdir(outputDirectory, { recursive: true });
const packageMetadata = JSON.parse(
  await readFile(join(managedPlaywrightPath, "package.json"), "utf8"),
);
const require = createRequire(import.meta.url);
const { chromium } = require(managedPlaywrightPath);
const axeSource = await readFile(join(guiRoot, "node_modules", "axe-core", "axe.min.js"), "utf8");
const scratchRoot = await mkdtemp(join(tmpdir(), "commandagent-g1-gui-smoke-"));
const providerProbeBin = providerOnly
  ? await createProviderProbeBinary(openaiCompatibleKeyEnv)
  : null;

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
    try {
      results.push(
        await (providerOnly
          ? runProviderCase(smokeCase, providerProbeBin)
          : wizardOnly
          ? runWizardCase(smokeCase)
          : feedbackOnly
          ? runFeedbackCase(smokeCase)
          : pollingOnly
            ? runPollingCase(smokeCase)
            : runCase(smokeCase)),
      );
    } catch (reason) {
      results.push({
        id: smokeCase.id,
        base_path: smokeCase.buildBasePath,
        error: message(reason),
        ok: false,
      });
      break;
    }
  }
} finally {
  if (results.length === cases.length && results.every((result) => result.ok)) {
    await new Promise((resolveDelay) => setTimeout(resolveDelay, 1_000));
    await rm(scratchRoot, { recursive: true, force: true });
  }
}

const report = {
  schema_version: "commandagent.gui-smoke/v2",
  generated_at: new Date().toISOString(),
  playwright: {
    source: "managed_interaction_probe",
    version: packageMetadata.version,
  },
  delegate: {
    mode: providerOnly
      ? "provider_propagation"
      : wizardOnly
        ? "pack_wizard"
        : readOnly
          ? "read_only"
          : overviewOnly
            ? "overview_only"
            : gateOneOnly
              ? "gate_one_only"
              : feedbackOnly
                ? "feedback_only"
                : pollingOnly
                  ? "polling_only"
                  : "full_trial",
    commandagent_bin: providerProbeBin ?? commandagentBin,
    provider: providerOnly ? "openai+gemini+ollama+openai-compatible" : "ollama",
    model,
    fixture: fixtureRoot,
    scratch_runtime:
      results.length === cases.length && results.every((result) => result.ok)
        ? "removed_after_success"
        : scratchRoot,
  },
  help_map: {
    checks: helpMapChecks,
    path: "docs/user/gui-help-map.md",
    ok: helpMapOk,
  },
  cases: results,
  ok: helpMapOk && results.every((result) => result.ok),
};
await writeFile(join(outputDirectory, "browser-smoke.json"), `${JSON.stringify(report, null, 2)}\n`);
console.log(JSON.stringify(report, null, 2));
if (!report.ok) process.exitCode = 1;

async function createProviderProbeBinary(keyEnv) {
  const path = join(scratchRoot, "provider-probe-commandagent");
  const terminalEvents = await readFile(
    join(repositoryRoot, "tests/fixtures/gui_cli_events.jsonl"),
    "utf8",
  );
  const script = [
    "#!/bin/sh",
    'if [ "${1-}" = "--version" ]; then',
    "  printf 'commandagent 0.1.0 provider-probe\\n'",
    "  exit 0",
    "fi",
    'run_directory=${COMMANDAGENT_EVAL_EVENTS%/*}',
    'printf \'%s\\n\' "$@" > "$run_directory/delegated-args.txt"',
    'env | cut -d= -f1 | sort > "$run_directory/delegated-env-names.txt"',
    `if [ -n "\${${keyEnv}-}" ]; then`,
    '  printf \'present\\n\' > "$run_directory/key-env-state.txt"',
    "else",
    '  printf \'absent\\n\' > "$run_directory/key-env-state.txt"',
    "fi",
    `printf '%s' '${terminalEvents.replaceAll("'", "'\\''")}' > "$COMMANDAGENT_EVAL_EVENTS"`,
    "",
  ].join("\n");
  await writeFile(path, script, { mode: 0o700 });
  await chmod(path, 0o700);
  return path;
}

async function runProviderCase(smokeCase, probeBinary) {
  const executionRoot = join(scratchRoot, `${smokeCase.id}-provider-execution`);
  await mkdir(executionRoot, { recursive: true });
  await runChecked("npm", ["run", "build"], guiRoot, {
    ...process.env,
    GUI_BASE_PATH: smokeCase.buildBasePath,
  });
  const server = await startServer(
    smokeCase.serverBasePath,
    executionRoot,
    probeBinary,
    [
      "--openai-compatible-base-url",
      openaiCompatibleBaseUrl,
      "--openai-compatible-api-key-env",
      openaiCompatibleKeyEnv,
      "--openai-compatible-context-budget",
      openaiCompatibleContextBudget,
    ],
    { [openaiCompatibleKeyEnv]: openaiCompatibleKeyValue },
  );
  const browser = await chromium.launch({ headless: true });
  const page = await browser.newPage({ viewport: { width: 1440, height: 1050 } });
  const consoleErrors = [];
  page.on("console", (entry) => {
    if (entry.type() === "error") consoleErrors.push(entry.text());
  });
  try {
    let created = null;
    await page.route("**/api/sessions", async (route) => {
      if (route.request().method() !== "POST") return route.fallback();
      const response = await route.fetch();
      created = await response.json();
      await route.fulfill({ response });
    });
    const prefix = displayBasePath(smokeCase.serverBasePath);
    const trialUrl = new URL(`${prefix}try/`, server.origin).href;
    const response = await page.goto(trialUrl, { waitUntil: "networkidle" });
    await page
      .locator("[data-testid='trial-provider'] option[value='gemini']")
      .waitFor({ state: "attached" });
    await page
      .locator("[data-testid='trial-planner-provider'] option[value='gemini']")
      .waitFor({ state: "attached" });
    await page
      .locator("[data-testid='trial-provider'] option[value='openai-compatible']")
      .waitFor({ state: "attached" });
    const providers = [];
    const rolePairs = [
      { executorProvider: "openai", plannerProvider: "gemini", think: null },
      { executorProvider: "gemini", plannerProvider: "openai", think: null },
      { executorProvider: "ollama", plannerProvider: "openai", think: "high" },
      { executorProvider: "openai-compatible", plannerProvider: "ollama", think: "high" },
      { executorProvider: "ollama", plannerProvider: "openai-compatible", think: "high" },
    ];
    for (const [index, { executorProvider, plannerProvider, think }] of rolePairs.entries()) {
      const executorModel = `${executorProvider}-executor-model`;
      const plannerModel = `${plannerProvider}-planner-model`;
      await page.locator("[data-testid='trial-goal']").fill("Create a CLI --pattern filter command");
      await page.locator("[data-testid='trial-token']").fill(trialCredential);
      await page.locator("[data-testid='trial-provider']").selectOption(executorProvider);
      await page.locator("[data-testid='trial-planner-provider']").selectOption(plannerProvider);
      const thinkControl = page.locator("[data-testid='trial-think']");
      const thinkDisabled = await thinkControl.isDisabled();
      if (think !== null) await thinkControl.selectOption(think);
      await page.locator("[data-testid='trial-executor-model']").fill(executorModel);
      await page.locator("[data-testid='trial-planner-model']").fill(plannerModel);
      await page.locator("[data-testid='check-contract']").click();
      await page.locator("[data-testid='gate-one-card']").waitFor();
      const gateOneText = await page.locator("[data-testid='gate-one-card-markdown']").innerText();
      await page.locator("[data-testid='gate-one-confirm']").check();
      created = null;
      const createRequestPromise = page.waitForRequest((candidate) => {
        const url = new URL(candidate.url());
        return candidate.method() === "POST" && url.pathname.endsWith("/api/sessions");
      });
      const createResponsePromise = page.waitForResponse((candidate) => {
        const url = new URL(candidate.url());
        return candidate.request().method() === "POST" && url.pathname.endsWith("/api/sessions");
      });
      await page.locator("[data-testid='launch-session']").click();
      const [createRequest, createResponse] = await Promise.all([
        createRequestPromise,
        createResponsePromise,
      ]);
      if (created === null) {
        throw new Error("POST /api/sessions response body was not captured");
      }
      const createBody = createRequest.postDataJSON();
      const runDirectory = join(executionRoot, ".commandagent", "runs", created.id);
      const delegatedArgs = (
        await readEventually(join(runDirectory, "delegated-args.txt"))
      ).trim().split("\n");
      const delegatedEnvNames = (
        await readEventually(join(runDirectory, "delegated-env-names.txt"))
      ).trim().split("\n");
      const keyEnvState = (
        await readEventually(join(runDirectory, "key-env-state.txt"))
      ).trim();
      await page.locator("[data-testid='terminal-gate']").waitFor({ timeout: 10_000 });
      const identityText = await page.locator("[data-testid='trial-run-identity']").innerText();
      const executorIdentity = await page
        .locator("[data-testid='trial-run-identity-executor-model']")
        .innerText();
      const plannerIdentity = await page
        .locator("[data-testid='trial-run-identity-planner-model']")
        .innerText();
      const thinkIdentityControl = page.locator("[data-testid='trial-run-identity-think']");
      const thinkIdentity = (await thinkIdentityControl.count()) === 0
        ? null
        : await thinkIdentityControl.innerText();
      const cliThinkArgument = delegatedArgs.find((argument) => argument.startsWith("--think="));
      const cliThink = cliThinkArgument?.slice("--think=".length) ?? null;
      const usesEndpoint =
        executorProvider === "openai-compatible" || plannerProvider === "openai-compatible";
      const result = {
        executor_provider: executorProvider,
        planner_provider: plannerProvider,
        request_provider: createBody.provider,
        request_planner_provider: createBody.planner_provider,
        request_think: createBody.think,
        cli_provider: cliArgumentValue(delegatedArgs, "--provider"),
        cli_planner_provider: cliArgumentValue(delegatedArgs, "--planner-provider"),
        cli_model: cliArgumentValue(delegatedArgs, "--model"),
        cli_planner_model: cliArgumentValue(delegatedArgs, "--planner-model"),
        cli_base_url: cliArgumentValue(delegatedArgs, "--base-url"),
        cli_api_key_env: cliArgumentValue(delegatedArgs, "--api-key-env"),
        cli_context_budget: cliArgumentValue(delegatedArgs, "--context-budget"),
        key_env_state: keyEnvState,
        env_names_include_key: delegatedEnvNames.includes(openaiCompatibleKeyEnv),
        cli_think: cliThink,
        gate_one_text: gateOneText,
        identity_executor: executorIdentity,
        identity_planner: plannerIdentity,
        identity_think: thinkIdentity,
        identity_text: identityText,
        think_control_disabled: thinkDisabled,
      };
      const thinkOk = think === null
        ? thinkDisabled && result.request_think === null && cliThink === null &&
          thinkIdentity === null && !gateOneText.includes("Ollama thinking:")
        : !thinkDisabled && result.request_think === think && cliThink === think &&
          thinkIdentity === think && gateOneText.includes(`Ollama thinking: ${think}`);
      const endpointOk = usesEndpoint
        ? result.cli_base_url === openaiCompatibleBaseUrlNormalized &&
          result.cli_api_key_env === openaiCompatibleKeyEnv &&
          result.cli_context_budget === openaiCompatibleContextBudget &&
          result.key_env_state === "present" &&
          result.env_names_include_key &&
          gateOneText.includes(
            `OpenAI-compatible base URL: ${openaiCompatibleBaseUrlNormalized}`,
          ) &&
          gateOneText.includes(`Context budget: ${openaiCompatibleContextBudget}`)
        : result.cli_base_url === null &&
          result.cli_api_key_env === null &&
          result.cli_context_budget === null &&
          result.key_env_state === "absent" &&
          !result.env_names_include_key &&
          !gateOneText.includes("OpenAI-compatible base URL:");
      const keyValueAbsent =
        !JSON.stringify(createBody).includes(openaiCompatibleKeyValue) &&
        !gateOneText.includes(openaiCompatibleKeyValue) &&
        !identityText.includes(openaiCompatibleKeyValue) &&
        !delegatedArgs.join("\n").includes(openaiCompatibleKeyValue);
      result.ok =
        createResponse.status() === 202 &&
        result.request_provider === executorProvider &&
        result.request_planner_provider === plannerProvider &&
        result.cli_provider === executorProvider &&
        result.cli_planner_provider === plannerProvider &&
        result.cli_model === executorModel &&
        result.cli_planner_model === plannerModel &&
        gateOneText.includes(`実行モデル: ${executorProvider} / ${executorModel}`) &&
        gateOneText.includes(`計画モデル: ${plannerProvider} / ${plannerModel}`) &&
        executorIdentity === `${executorProvider} / ${executorModel}` &&
        plannerIdentity === `${plannerProvider} / ${plannerModel}` &&
        endpointOk &&
        keyValueAbsent &&
        thinkOk;
      providers.push(result);
      await page
        .locator("[data-testid='runtime-status'][data-session-state='idle']")
        .waitFor({ timeout: 10_000 });
      if (index < rolePairs.length - 1) {
        await page.locator("[data-testid='close-session']").click();
        const previousOrigin = await page.evaluate(() => performance.timeOrigin);
        await page.locator("[data-testid='start-new-run']").click();
        await page.waitForFunction(
          (origin) => performance.timeOrigin !== origin,
          previousOrigin,
        );
        await page
          .locator("[data-testid='trial-provider'] option[value='gemini']")
          .waitFor({ state: "attached" });
        await page
          .locator("[data-testid='trial-planner-provider'] option[value='gemini']")
          .waitFor({ state: "attached" });
        await page
          .locator("[data-testid='trial-provider'] option[value='openai-compatible']")
          .waitFor({ state: "attached" });
      }
    }
    await page.screenshot({
      fullPage: true,
      path: join(outputDirectory, `${smokeCase.id}-provider-propagation.png`),
    });
    return {
      id: smokeCase.id,
      base_path: smokeCase.buildBasePath,
      status: response?.status() ?? 0,
      providers,
      unexpected_console_errors: consoleErrors,
      ok:
        response?.status() === 200 &&
        providers.length === rolePairs.length &&
        providers.every((provider) => provider.ok) &&
        consoleErrors.length === 0,
    };
  } finally {
    await browser.close();
    server.stop();
  }
}

async function runWizardCase(smokeCase) {
  const executionRoot = join(scratchRoot, `${smokeCase.id}-wizard-execution`);
  await mkdir(executionRoot, { recursive: true });
  await runChecked("npm", ["run", "build"], guiRoot, {
    ...process.env,
    GUI_BASE_PATH: smokeCase.buildBasePath,
  });
  const server = await startServer(smokeCase.serverBasePath, executionRoot);
  const browser = await chromium.launch({ headless: true });
  const page = await browser.newPage({ viewport: { width: 1440, height: 1050 } });
  const consoleErrors = [];
  page.on("console", (entry) => {
    if (entry.type() === "error") consoleErrors.push(entry.text());
  });
  try {
    const wizard = await probePackWizard(
      page,
      browser,
      server.origin,
      smokeCase.serverBasePath,
    );
    const expectedFailureConsoleErrors = consoleErrors.filter((entry) =>
      entry.includes("server responded with a status of 422"),
    );
    const unexpectedConsoleErrors = consoleErrors.filter(
      (entry) => !entry.includes("server responded with a status of 422"),
    );
    return {
      id: smokeCase.id,
      base_path: smokeCase.buildBasePath,
      pack_wizard: wizard,
      expected_verification_failure_console_errors: expectedFailureConsoleErrors,
      unexpected_console_errors: unexpectedConsoleErrors,
      ok:
        wizard.ok &&
        expectedFailureConsoleErrors.length === 1 &&
        unexpectedConsoleErrors.length === 0,
    };
  } finally {
    await browser.close();
    server.stop();
  }
}

async function runFeedbackCase(smokeCase) {
  const executionRoot = join(scratchRoot, smokeCase.id);
  await mkdir(executionRoot, { recursive: true });
  await runChecked("npm", ["run", "build"], guiRoot, {
    ...process.env,
    GUI_BASE_PATH: smokeCase.buildBasePath,
  });
  const server = await startServer(smokeCase.serverBasePath, executionRoot);
  const browser = await chromium.launch({ headless: true });
  try {
    const feedback = await probeTrialFeedback(browser, server.origin, smokeCase.serverBasePath);
    const sessionIndexLease = await probeSessionIndexLease(
      browser,
      server.origin,
      smokeCase.serverBasePath,
    );
    return {
      id: smokeCase.id,
      base_path: smokeCase.buildBasePath,
      trial_feedback: feedback,
      session_index_lease: sessionIndexLease,
      ok: feedback.ok && sessionIndexLease.ok,
    };
  } finally {
    await browser.close();
    server.stop();
  }
}

async function runPollingCase(smokeCase) {
  const executionRoot = join(scratchRoot, smokeCase.id);
  await mkdir(executionRoot, { recursive: true });
  await runChecked("npm", ["run", "build"], guiRoot, {
    ...process.env,
    GUI_BASE_PATH: smokeCase.buildBasePath,
  });
  const server = await startServer(smokeCase.serverBasePath, executionRoot);
  const browser = await chromium.launch({ headless: true });
  try {
    const polling = await probeTenMinutePolling(browser, server.origin, smokeCase.serverBasePath);
    return {
      id: smokeCase.id,
      base_path: smokeCase.buildBasePath,
      duration_ms: polling.duration_ms,
      fixed_750ms_calls: polling.fixed_750ms_calls,
      observed_call_count: polling.observed_call_count,
      observed_calls: polling.observed_calls,
      conditional_requests: polling.conditional_requests,
      reduction_percent: polling.reduction_percent,
      ok: polling.ok,
    };
  } finally {
    await browser.close();
    server.stop();
  }
}

async function runCase(smokeCase) {
  const startedAt = Date.now();
  const executionRoot = join(scratchRoot, smokeCase.id);
  await cp(fixtureRoot, executionRoot, { recursive: true });
  const canonicalExecutionRoot = await realpath(executionRoot);
  await runChecked("npm", ["run", "build"], guiRoot, {
    ...process.env,
    GUI_BASE_PATH: smokeCase.buildBasePath,
  });
  const server = await startServer(smokeCase.serverBasePath, executionRoot);
  const browser = await chromium.launch({ headless: true });
  const page = await browser.newPage({ viewport: { width: 1440, height: 1050 } });
  const consoleErrors = [];
  const apiCalls = [];
  let missingScoreMap404 = 0;
  page.on("console", (entry) => {
    if (entry.type() === "error") consoleErrors.push(entry.text());
  });
  page.on("response", (response) => {
    const url = new URL(response.url());
    if (url.pathname.endsWith("/api/maps/score-time.svg") && response.status() === 404) {
      missingScoreMap404 += 1;
    }
    if (url.pathname.includes("/api/session")) {
      apiCalls.push({
        method: response.request().method(),
        path: `${url.pathname}${url.search}`,
        status: response.status(),
      });
    }
  });

  try {
    const prefix = displayBasePath(smokeCase.serverBasePath);
    const dashboardUrl = new URL(prefix, server.origin).href;
    const response = await page.goto(dashboardUrl, { waitUntil: "networkidle" });
    const hero = page.locator("[data-testid='overview-hero']");
    await hero.waitFor();
    const heading = await page.locator("h1").innerText();
    const dashboardTitle = await page.title();
    await page.locator("[data-testid='runtime-status'][data-trial-available='true'][data-session-state='idle']").waitFor();
    const runtimeStatus = page.locator("[data-testid='runtime-status']");
    const idleRuntimeText = await runtimeStatus.innerText();
    const runtimeLiveRegion = await runtimeStatus.evaluate((node) => ({
      aria_atomic: node.getAttribute("aria-atomic"),
      aria_live: node.getAttribute("aria-live"),
    }));
    const runtimeLiveRegionIsPoliteAtomic =
      runtimeLiveRegion.aria_live === "polite" && runtimeLiveRegion.aria_atomic === "true";
    const heroText = await hero.innerText();
    const expectedPrefix = smokeCase.serverBasePath === "/" ? "/" : `${smokeCase.serverBasePath}/`;
    const internalLinks = await page.locator("a[href]").evaluateAll((links) =>
      links.map((link) => link.getAttribute("href") ?? ""),
    );
    const linksUseBasePath = internalLinks.every((link) => link.startsWith(expectedPrefix));
    const primaryNavigation = await page.locator(".sidebar .nav-link").allInnerTexts();
    const trialCta = page.locator("[data-testid='overview-trial-cta']");
    const trialCtaHref = await trialCta.getAttribute("href");
    const assetsLink = await page.locator("[data-testid='assets-link']").getAttribute("href");
    const measurementsLink = await page.locator("[data-testid='overview-measurements-link']").getAttribute("href");
    const runsLink = await page.locator("[data-testid='overview-runs-link']").getAttribute("href");
    const firstUseRouteHrefs = await page
      .locator(".getting-started-route-grid a")
      .evaluateAll((links) => links.map((link) => link.getAttribute("href")));
    const extensionLayerCount = await page.locator("[data-testid='overview-extension-layers'] > li").count();
    const detailedDashboardCount = await page.locator(
      "[data-testid='score-time-map'], [data-testid='run-count'], [data-testid='run-total-count'], .bands-panel, .run-table",
    ).count();
    const overviewResourcePaths = await page.evaluate(() =>
      performance
        .getEntriesByType("resource")
        .map((entry) => new URL(entry.name).pathname)
        .filter((path) => path.includes("/api/")),
    );
    const overviewAvoidsOperationalFetches = overviewResourcePaths.every(
      (path) => !path.endsWith("/api/runs") && !path.endsWith("/api/bands") && !path.includes("/api/maps/"),
    );
    const runIndex = await page.evaluate(async () => {
      const pathname = window.location.pathname;
      const apiRoot = pathname.endsWith("/proxy/commandagent/")
        ? "/proxy/commandagent/api/"
        : "/api/";
      const result = await fetch(`${apiRoot}runs`);
      return result.json();
    });
    const headingOutline = await page.locator(".overview-landing").evaluate((landing) => {
      const headings = [...landing.querySelectorAll("h2, h3")];
      const levels = headings.map((item) => Number(item.tagName.slice(1)));
      const sections = [...landing.querySelectorAll(":scope > section")];
      return {
        headings: headings.map((item) => item.textContent?.trim()),
        no_skipped_levels: levels.every((level, index) => index === 0 || level <= levels[index - 1] + 1),
        sections_labelled: sections.every((section) => {
          const id = section.getAttribute("aria-labelledby");
          return id !== null && document.getElementById(id) !== null;
        }),
      };
    });
    await trialCta.focus();
    const trialCtaFocus = await trialCta.evaluate((link) => {
      const style = getComputedStyle(link);
      return {
        active: document.activeElement === link,
        outline_style: style.outlineStyle,
        outline_width: style.outlineWidth,
      };
    });
    await page.emulateMedia({ reducedMotion: "reduce" });
    const reducedMotion = await page.evaluate(() => ({
      matches: window.matchMedia("(prefers-reduced-motion: reduce)").matches,
      transition_duration: getComputedStyle(document.querySelector("[data-testid='overview-trial-cta']")).transitionDuration,
    }));
    const dashboard = {
      assets_link: assetsLink,
      extension_layer_count: extensionLayerCount,
      first_use_route_hrefs: firstUseRouteHrefs,
      hero_text: heroText,
      heading_outline: headingOutline,
      measurements_link: measurementsLink,
      operational_dashboard_element_count: detailedDashboardCount,
      operational_resource_paths: overviewResourcePaths,
      avoids_operational_fetches: overviewAvoidsOperationalFetches,
      primary_navigation: primaryNavigation,
      reduced_motion: reducedMotion,
      runs_link: runsLink,
      status: response?.status() ?? 0,
      heading,
      title: dashboardTitle,
      trial_cta_focus: trialCtaFocus,
      trial_cta_href: trialCtaHref,
      runtime_live_region: runtimeLiveRegion,
    };
    const shellNavigation = await probeShellNavigation(
      browser,
      server.origin,
      smokeCase.serverBasePath,
    );
    const dashboardOk =
      response?.status() === 200 &&
      heading === "概要" &&
      dashboardTitle === "概要 | CommandAgent" &&
      heroText.includes("目標を、検証可能なコードに。") &&
      heroText.includes("失敗") &&
      linksUseBasePath &&
      JSON.stringify(primaryNavigation) ===
        JSON.stringify([
          "01\n概要",
          "02\nトライアル",
          "03\n拡張",
          "04\nリポジトリ実行記録",
          "05\n計測",
        ]) &&
      trialCtaHref === `${expectedPrefix}try/` &&
      assetsLink === `${expectedPrefix}assets/` &&
      measurementsLink === `${expectedPrefix}measurements/` &&
      runsLink === `${expectedPrefix}runs/?id=` &&
      JSON.stringify(firstUseRouteHrefs) === JSON.stringify([
        `${expectedPrefix}try/`,
        `${expectedPrefix}try/status/`,
        `${expectedPrefix}try/history/`,
        `${expectedPrefix}try/history/detail/`,
      ]) &&
      extensionLayerCount === 4 &&
      detailedDashboardCount === 0 &&
      overviewAvoidsOperationalFetches &&
      headingOutline.no_skipped_levels &&
      headingOutline.sections_labelled &&
      trialCtaFocus.active &&
      trialCtaFocus.outline_style !== "none" &&
      trialCtaFocus.outline_width !== "0px" &&
      reducedMotion.matches &&
      reducedMotion.transition_duration !== "0.15s" &&
      runtimeLiveRegionIsPoliteAtomic &&
      shellNavigation.ok;
    const dashboardAccessible =
      headingOutline.no_skipped_levels &&
      headingOutline.sections_labelled &&
      trialCtaFocus.active &&
      trialCtaFocus.outline_style !== "none";
    await page.addScriptTag({ content: axeSource });
    const axeLanding = await page.evaluate(async () => {
      const result = await window.axe.run(document, {
        runOnly: { type: "tag", values: ["wcag2a", "wcag2aa"] },
      });
      return {
        violationCount: result.violations.length,
        violations: result.violations.map((violation) => ({
          id: violation.id,
          targets: violation.nodes.flatMap((node) => node.target),
        })),
      };
    });
    const dashboardPassesAxe = axeLanding.violationCount === 0;

    const gettingStarted = page.locator("[data-testid='getting-started']");
    await gettingStarted.waitFor();
    const gettingStartedText = await gettingStarted.textContent();
    const dashboardHelpCopy = helpMapEntries
      .filter((entry) => entry.source === "gui/components/getting-started.tsx")
      .every((entry) => gettingStartedText?.includes(entry.copy));
    await page.screenshot({
      fullPage: true,
      path: join(outputDirectory, `${smokeCase.id}-getting-started.png`),
    });
    const prerequisiteStatuses = await page
      .locator("[data-testid='getting-started-prerequisites'] .prerequisite-row")
      .evaluateAll((rows) => rows.map((row) => row.getAttribute("data-status")));
    const reloadResponse = await page.reload({ waitUntil: "networkidle" });
    await hero.waitFor();
    const directReloadKeepsTrialCta =
      reloadResponse?.status() === 200 &&
      (await page.locator("[data-testid='overview-trial-cta']").getAttribute("href")) === `${expectedPrefix}try/`;
    await page.locator("[data-testid='getting-started-sample']").click();
    await page.locator("[data-testid='gate-one-primer']").waitFor();
    await page
      .locator("[data-testid='trial-pack'] option[value='cli-assist@1.0.0']")
      .waitFor({ state: "attached" });
    const samplePreset = {
      goal: await page.locator("[data-testid='trial-goal']").inputValue(),
      profile: await page.locator("[data-testid='trial-profile']").inputValue(),
      pack: await page.locator("[data-testid='trial-pack']").inputValue(),
      primer: await page.locator("[data-testid='gate-one-primer']").innerText(),
    };
    await page.locator("[data-testid='trial-token']").fill(trialCredential);
    await page.locator("[data-testid='trial-executor-model']").fill(model);
    await page.locator("[data-testid='trial-planner-model']").fill(model);
    await page.locator("[data-testid='check-contract']").click();
    const sampleGateOne = await page.locator("[data-testid='gate-one-card-markdown']").innerText();
    const sampleIdentityUnchanged =
      sampleGateOne.includes("新しい機能を作成 (create)") &&
      sampleGateOne.includes("絞り込み (filter)");
    const samplePresetOk =
      samplePreset.goal === japaneseSampleGoal &&
      samplePreset.profile === "python-cli" &&
      samplePreset.pack === "cli-assist@1.0.0" &&
      samplePreset.primer.includes("Gate 1 は CLI 実行前の確認です") &&
      sampleIdentityUnchanged;
    await page.goBack({ waitUntil: "networkidle" });
    await gettingStarted.waitFor();
    const runtimeStates = await probeOverviewRuntimeStates(
      browser,
      server.origin,
      smokeCase.serverBasePath,
    );
    const overviewMobile = await probeMobile(browser, server.origin, smokeCase.serverBasePath);
    const gettingStartedOk =
      prerequisiteStatuses.length === 4 &&
      prerequisiteStatuses.every((status) =>
        status === "ready" || status === "unconfigured" || status === "action_required"
      ) &&
      dashboardHelpCopy &&
      samplePresetOk &&
      directReloadKeepsTrialCta;
    const trialComposeRegression = await probeTrialComposeRegression(
      browser,
      server.origin,
      smokeCase.serverBasePath,
    );
    dashboard.getting_started = {
      mapped_help_copy_visible: dashboardHelpCopy,
      prerequisite_statuses: prerequisiteStatuses,
      sample_preset: samplePreset,
      sample_gate_one: {
        identity_is_create_filter: sampleIdentityUnchanged,
        visible_text: sampleGateOne,
      },
      direct_reload_keeps_trial_cta: directReloadKeepsTrialCta,
    };
    dashboard.trial_compose_regression = trialComposeRegression;
    dashboard.runtime_states = runtimeStates;

    await page.screenshot({
      fullPage: true,
      path: join(outputDirectory, `${smokeCase.id}-dashboard.png`),
    });
    if (overviewOnly) {
      return {
        id: smokeCase.id,
        base_path: smokeCase.buildBasePath,
        dashboard,
        shell_navigation: shellNavigation,
        links_use_base_path: linksUseBasePath,
        landing_accessibility: headingOutline,
        axe_landing: axeLanding,
        mobile: overviewMobile,
        runtime_states: runtimeStates,
        elapsed_seconds: (Date.now() - startedAt) / 1000,
        unexpected_console_errors: consoleErrors,
        ok:
          dashboardOk &&
          dashboardAccessible &&
          dashboardPassesAxe &&
          gettingStartedOk &&
          overviewMobile.ok &&
          runtimeStates.ok &&
          trialComposeRegression.ok &&
          consoleErrors.length === 0,
      };
    }
    const assets = await probePage(
      page,
      server.origin,
      smokeCase.serverBasePath,
      "assets/",
      "拡張",
      "拡張 | CommandAgent",
    );
    const extensionCatalog = await probeExtensionCatalog(page);
    const readOnlyUi = await probeReadOnlyUi(
      page,
      server.origin,
      smokeCase.serverBasePath,
      runIndex,
      smokeCase.id,
    );
    const measurements = readOnlyUi.pages.measurements;
    const runDetail = readOnlyUi.pages.run_detail;
    const archiveRunsAbsent =
      runIndex.runs.length === 0 &&
      runIndex.total === 0 &&
      readOnlyUi.archive_absent !== undefined;
    const filterAllowedMissingMapErrors = (entries) => {
      let allowedMissingMap404Errors = archiveRunsAbsent ? missingScoreMap404 : 0;
      return entries.filter((entry) => {
        if (
          allowedMissingMap404Errors > 0 &&
          entry.includes("Failed to load resource: the server responded with a status of 404")
        ) {
          allowedMissingMap404Errors -= 1;
          return false;
        }
        return true;
      });
    };
    const readOnlyConsoleErrors = filterAllowedMissingMapErrors(consoleErrors);
    const readOnlyOk =
      dashboardOk &&
      dashboardAccessible &&
      dashboardPassesAxe &&
      gettingStartedOk &&
      trialComposeRegression.ok &&
      assets.status === 200 &&
      assets.headingMatches &&
      assets.titleMatches &&
      extensionCatalog.ok &&
      readOnlyUi.ok &&
      readOnlyConsoleErrors.length === 0;

    if (readOnly) {
      const mobile = await probeMobile(browser, server.origin, smokeCase.serverBasePath);
      return {
        id: smokeCase.id,
        base_path: smokeCase.buildBasePath,
        dashboard,
        shell_navigation: shellNavigation,
        links_use_base_path: linksUseBasePath,
        landing_accessibility: headingOutline,
        axe_landing: axeLanding,
        runtime_states: runtimeStates,
        pages: { assets, extension_catalog: extensionCatalog, measurements, run_detail: runDetail },
        issue_75: readOnlyUi,
        mobile,
        elapsed_seconds: (Date.now() - startedAt) / 1000,
        unexpected_console_errors: readOnlyConsoleErrors,
        ok: readOnlyOk && mobile.ok,
      };
    }
    const pollingBudget = gateOneOnly
      ? null
      : await probeTenMinutePolling(browser, server.origin, smokeCase.serverBasePath);
    const trialFeedback = gateOneOnly
      ? null
      : await probeTrialFeedback(browser, server.origin, smokeCase.serverBasePath);
    const sessionIndexLease = gateOneOnly
      ? null
      : await probeSessionIndexLease(browser, server.origin, smokeCase.serverBasePath);

    const trialUrl = new URL(`${prefix}try/`, server.origin).href;
    const trialResponse = await page.goto(trialUrl, { waitUntil: "networkidle" });
    await page
      .locator("[data-testid='trial-profile'] option[value='python-cli']")
      .waitFor({ state: "attached" });
    const trialTitle = await page.title();
    const launchIdentityControls = page.locator(
      "[data-testid='trial-goal'], [data-testid='trial-token'], .trial-fields input, .trial-fields select",
    );
    const initialTrialFieldsEmpty =
      (await page.locator("[data-testid='trial-goal']").inputValue()) === "" &&
      (await page.locator("[data-testid='trial-executor-model']").inputValue()) === "" &&
      (await page.locator("[data-testid='trial-planner-model']").inputValue()) === "";
    await page.locator("[data-testid='check-contract']").click();
    const emptyGoalGuidance = await page.locator(".trial-error[role='alert']").innerText();
    await page.locator("[data-testid='trial-provider']").selectOption("lm-studio");
    const providerModelGuidance = await page
      .locator("[data-testid='trial-provider-model-hint']")
      .innerText();
    await page.locator("[data-testid='trial-provider']").selectOption("ollama");
    await page.locator("[data-testid='trial-goal']").fill("Create a CLI --pattern filter command");
    await page.locator("[data-testid='trial-token']").fill(trialCredential);
    await page.locator("[data-testid='trial-executor-model']").fill(model);
    await page.locator("[data-testid='trial-planner-model']").fill(model);
    const desktopTrialAlignment = await trialControlAlignment(page);
    const requestLayout = await probeTrialLayout(
      page,
      "compose",
      "[data-testid='check-contract']",
      [],
    );
    await page.setViewportSize({ width: 390, height: 844 });
    const mobileTrialAlignment = await trialControlAlignment(page);
    await page.setViewportSize({ width: 1440, height: 1050 });
    await page.locator("[data-testid='check-contract']").click();
    await page.locator("[data-testid='gate-one-card']").waitFor();
    const gateOneLayout = await probeTrialLayout(
      page,
      "gate_1",
      "[data-testid='launch-session']",
      ["gate-one-card"],
    );
    const cardMarkdown = page.locator("[data-testid='gate-one-card-markdown']");
    await cardMarkdown.waitFor();
    const launch = page.locator("[data-testid='launch-session']");
    const launchDisabledBeforeConfirmation = await launch.isDisabled();
    const gateOneText = await page.locator("[data-testid='gate-one-card']").innerText();
    const cardMarkdownText = await cardMarkdown.innerText();
    const gateOneCopyIsPlain = [
      "Gate 1 — 実行前の確認",
      "必須チェック",
      "C1 — 実行動作",
      "C2 — ヘルプの正確さ",
      "C3 — 出力の正確さ",
      "C4 — 再現性",
      "全必須チェックに合格した実行: 3件中0件 (0%)",
    ].every((expected) => cardMarkdownText.includes(expected)) &&
      gateOneText.includes("GATE 1 / 見積り") &&
      !gateOneText.includes("MEASURED PRICE TAG");
    const gateOneHashLayoutDesktop = await probeGateOneHashLayout(page, 1440);
    const deniedWithoutConfirmation = await page.evaluate(
      async ({ apiUrl, modelName, trialToken }) => {
        const result = await fetch(apiUrl, {
          method: "POST",
          headers: {
            authorization: `Bearer ${trialToken}`,
            "content-type": "application/json",
          },
          body: JSON.stringify({
            goal: "Create a CLI --pattern filter command",
            profile: "python-cli",
            provider: "ollama",
            model: modelName,
            planner_provider: "ollama",
            planner_model: modelName,
          }),
        });
        return { status: result.status, body: await result.json() };
      },
      {
        apiUrl: new URL(`${prefix}api/sessions`, server.origin).href,
        modelName: model,
        trialToken: trialCredential,
      },
    );
    await page.screenshot({
      fullPage: true,
      path: join(outputDirectory, `${smokeCase.id}-gate-1.png`),
    });
    await page.setViewportSize({ width: 390, height: 844 });
    const gateOneHashLayoutMobile = await probeGateOneHashLayout(page, 390);
    await page.screenshot({
      fullPage: true,
      path: join(outputDirectory, `${smokeCase.id}-gate-1-mobile.png`),
    });

    if (gateOneOnly) {
      const gateOneRecovery = await probeGateOneRecovery(page, {
        goal: "Create a CLI --pattern filter command",
        model,
        pack: "",
        plannerModel: model,
        plannerProvider: "ollama",
        profile: "python-cli",
        provider: "ollama",
        token: trialCredential,
        workingDirectory: "",
      });
      const expectedNegativeConsoleErrors = consoleErrors.filter(
        (entry) =>
          ["status of 401", "status of 412", "status of 428"].some((status) =>
            entry.includes(status),
          ),
      );
      const unexpectedConsoleErrors = consoleErrors.filter(
        (entry) => !expectedNegativeConsoleErrors.includes(entry),
      );
      return {
        id: smokeCase.id,
        base_path: smokeCase.buildBasePath,
        gate_1: {
          card_markdown_visible_text: cardMarkdownText,
          copy_is_plain_japanese: gateOneCopyIsPlain,
          hash_layout: {
            desktop_1440: gateOneHashLayoutDesktop,
            mobile_390: gateOneHashLayoutMobile,
          },
          recovery: gateOneRecovery,
          visible_text: gateOneText,
        },
        elapsed_seconds: (Date.now() - startedAt) / 1000,
        expected_negative_console_errors: expectedNegativeConsoleErrors,
        trial_compose_regression: trialComposeRegression,
        unexpected_console_errors: unexpectedConsoleErrors,
        ok:
          trialResponse?.status() === 200 &&
          trialTitle === "トライアル実行指示 | CommandAgent" &&
          launchDisabledBeforeConfirmation &&
          gateOneCopyIsPlain &&
          gateOneHashLayoutDesktop.ok &&
          gateOneHashLayoutMobile.ok &&
          gateOneLayout.ok &&
          gateOneRecovery.ok &&
          trialComposeRegression.ok &&
          deniedWithoutConfirmation.status === 428 &&
          ["status of 401", "status of 412", "status of 428"].every((status) =>
            expectedNegativeConsoleErrors.some((entry) => entry.includes(status)),
          ) &&
          unexpectedConsoleErrors.length === 0,
      };
    }

    const injectedFailureMode = smokeCase.id === "proxy-commandagent" ? "access" : "network";
    await installPollFailure(page, injectedFailureMode);
    await page.locator("[data-testid='gate-one-confirm']").check();
    await launch.click();
    await page.locator("[data-testid='session-progress']").waitFor();
    const gateTwoLayout = await probeTrialLayout(
      page,
      "gate_2",
      "[data-testid='session-progress'] .panel-heading",
      ["session-progress"],
    );
    const sessionId = await page.locator("[data-testid='session-progress'] h2").innerText();
    const gateTwoIdentityLocked = (await launchIdentityControls.count()) === 0;
    const tokenFocusAtGateTwo = {
      focused: false,
      stage: await page.locator("[data-testid='trial-stage-nav'] [aria-current='step'] strong").innerText(),
    };
    const degradedMonitor = page.locator("[data-testid='monitor-state'][data-monitor-status='degraded']");
    await degradedMonitor.waitFor();
    const degradedMonitorText = await degradedMonitor.innerText();
    const injectedFailureCount = await page.evaluate(
      () => window.__commandagentTrialPollInjection?.count ?? 0,
    );
    const connectedMonitor = page.locator(
      "[data-testid='monitor-state'][data-monitor-status='connected']",
    );
    await connectedMonitor.waitFor();
    const connectedMonitorText = await connectedMonitor.innerText();
    await page.locator("[data-testid='runtime-status'][data-session-state='running']").waitFor({ timeout: 10_000 });
    const runningRuntimeText = await page.locator("[data-testid='runtime-status']").innerText();
    const runningHeaderLayout = await runtimeHeaderLayout(page);
    const executionScroll = await mobileStageScroll(page, "[data-testid='session-progress']");
    await page.screenshot({
      fullPage: true,
      path: join(outputDirectory, `${smokeCase.id}-gate-2-mobile.png`),
    });
    await page.setViewportSize({ width: 1440, height: 1050 });
    await page.screenshot({
      fullPage: true,
      path: join(outputDirectory, `${smokeCase.id}-gate-2.png`),
    });
    await page.setViewportSize({ width: 390, height: 844 });
    await page.locator("[data-testid='terminal-gate']").waitFor({ timeout: trialTimeoutMs });
    const terminalLayout = await probeTrialLayout(
      page,
      "terminal",
      ".next-action-card .secondary-action",
      ["terminal-gate"],
    );
    const terminalIdentityLocked = (await launchIdentityControls.count()) === 0;
    const terminalScroll = await mobileStageScroll(page, "[data-testid='terminal-gate']");
    await page.screenshot({
      fullPage: true,
      path: join(outputDirectory, `${smokeCase.id}-gate-terminal-mobile.png`),
    });
    const finalApi = await page.evaluate(
      async ({ apiUrl, trialToken }) => {
        const result = await fetch(apiUrl, {
          headers: { authorization: `Bearer ${trialToken}` },
        });
        return { status: result.status, body: await result.json() };
      },
      {
        apiUrl: new URL(`${prefix}api/sessions/${encodeURIComponent(sessionId)}`, server.origin).href,
        trialToken: trialCredential,
      },
    );
    const terminalText = await page.locator("[data-testid='terminal-gate']").innerText();
    const terminalHeading = await page
      .locator("[data-testid='terminal-result-heading']")
      .innerText();
    const expectedFinalGateLabel = finalApi.body.gate === "gate_3"
      ? "GATE 3（完了）"
      : "GATE 4（要対応）";
    const expectedTerminalHeading = finalApi.body.gate === "gate_3"
      ? "すべての必須チェックに合格しました"
      : "実行結果と次の一手を確認してください";
    const terminalHeadingIsPlain = terminalHeading === expectedTerminalHeading &&
      terminalHeading !== finalApi.body.assurance;
    const terminalVerdictSummary = await page
      .locator("[data-testid='terminal-verdict-summary']")
      .innerText();
    const terminalAssuranceSummary = await page
      .locator("[data-testid='terminal-assurance-summary']")
      .innerText();
    const terminalStatusSummary = await page
      .locator("[data-testid='terminal-status-summary']")
      .innerText();
    await page.locator("[data-testid='trial-session-files']").waitFor();
    await page.locator("[data-testid='trial-events-open']").click();
    await page.waitForFunction(
      () => document.querySelector("[data-testid='trial-file-viewer'] h2")?.textContent === "events.jsonl",
    );
    const eventsViewer = await page.locator("[data-testid='trial-file-viewer']").evaluate((viewer) => ({
      heading: viewer.querySelector("h2")?.textContent ?? "",
      path: viewer.querySelector("header code")?.textContent ?? "",
      content: viewer.querySelector("pre")?.textContent ?? "",
    }));
    await page.locator("[data-testid='trial-summary-open']").click();
    await page.waitForFunction(
      () => document.querySelector("[data-testid='trial-file-viewer'] h2")?.textContent === "summary.md",
    );
    const summaryViewer = await page.locator("[data-testid='trial-file-viewer']").evaluate((viewer) => ({
      heading: viewer.querySelector("h2")?.textContent ?? "",
      path: viewer.querySelector("header code")?.textContent ?? "",
      content: viewer.querySelector("pre")?.textContent ?? "",
    }));
    const publicProjectionText = [
      gateOneText,
      JSON.stringify(finalApi.body),
      terminalText,
      eventsViewer.content,
      summaryViewer.content,
    ].join("\n");
    const executionRootHidden = [executionRoot, canonicalExecutionRoot]
      .every((root) => !publicProjectionText.includes(root));
    const executionRootPlaceholderVisible = gateOneText.includes("<execution-root>");
    await page.locator("[data-testid='runtime-status'][data-session-state='idle']").waitFor({ timeout: 10_000 });
    const completedRuntimeText = await page.locator("[data-testid='runtime-status']").innerText();
    await page.setViewportSize({ width: 1440, height: 1050 });
    await page.screenshot({
      fullPage: true,
      path: join(outputDirectory, `${smokeCase.id}-gate-terminal.png`),
    });
    await page.goto(new URL(`${prefix}try/history/`, server.origin).href, {
      waitUntil: "networkidle",
    });
    await page.locator("[data-testid='trial-session-index']").waitFor();
    const sessionIndexCallStart = apiCalls.length;
    const sessionIndexResponse = page.waitForResponse((candidate) => {
      const url = new URL(candidate.url());
      return (
        candidate.request().method() === "GET" &&
        url.pathname.endsWith("/api/sessions") &&
        candidate.status() === 200
      );
    });
    await Promise.all([
      sessionIndexResponse,
      page.locator("[data-testid='refresh-trial-sessions']").click(),
    ]);
    const indexedSession = page.locator(".session-list li").filter({ hasText: sessionId }).first();
    await indexedSession.waitFor();
    await page.waitForFunction(
      ({ gateLabel, id }) =>
        [...document.querySelectorAll(".session-list li")].some((row) => {
          const text = row.innerText;
          return text.includes(id) && text.includes(gateLabel);
        }),
      { gateLabel: expectedFinalGateLabel, id: sessionId },
    );
    const sessionIndexText = await indexedSession.innerText();
    const sessionIndexHref = await indexedSession
      .locator("[data-testid='session-route-link']")
      .getAttribute("href");
    const sessionIndexCalls = apiCalls.slice(sessionIndexCallStart);
    const sessionIndexOnlyGets =
      sessionIndexCalls.length >= 1 &&
      sessionIndexCalls.every((call) => call.method === "GET");
    const expectedStorageKey = trialTokenStorageKey(smokeCase.serverBasePath);
    const reconnectCallStart = apiCalls.length;
    await Promise.all([
      page.waitForNavigation({ waitUntil: "networkidle" }),
      indexedSession.locator("[data-testid='session-route-link']").click(),
    ]);
    await page.locator("[data-testid='terminal-gate']").waitFor();
    const sessionLinkCalls = apiCalls.slice(reconnectCallStart);
    const sessionLinkIssuedNoPost = sessionLinkCalls.every((call) => call.method !== "POST");
    const reloadSessionQuery = new URL(page.url()).searchParams.get("session");
    const reloadRestoredToken = await page.evaluate(
      ({ key, token }) => sessionStorage.getItem(key) === token,
      { key: expectedStorageKey, token: trialCredential },
    );
    await page.evaluate(
      ({ key, token }) => sessionStorage.setItem(key, `${token}-wrong`),
      { key: expectedStorageKey, token: trialCredential },
    );
    await page.reload({ waitUntil: "networkidle" });
    const authorizationGuidance = await page.locator(".trial-error[role='alert']").innerText();
    await page.waitForFunction(
      () => document.querySelector("[data-testid='trial-token']")?.value === "",
    );
    const rejectedTokenRemoved = await page.evaluate(
      () => !Object.values(sessionStorage).some((value) => value.includes("-wrong")),
    );
    await page.locator("[data-testid='trial-token']").fill(trialCredential);
    await page.locator("[data-testid='terminal-gate']").waitFor();
    const reconnectCalls = apiCalls.slice(reconnectCallStart);
    const reconnectMethods = reconnectCalls.map((call) => call.method);
    const reconnectOnlyGets =
      reconnectMethods.length >= 2 && reconnectMethods.every((method) => method === "GET");
    const browserStorage = await page.evaluate(() => ({
      localStorageValues: Object.values(localStorage),
      sessionStorageEntries: Object.entries(sessionStorage),
      url: window.location.href,
    }));
    const tokenStayedTabScoped =
      !browserStorage.url.includes(trialCredential) &&
      browserStorage.localStorageValues.every((value) => !value.includes(trialCredential)) &&
      browserStorage.sessionStorageEntries.some(
        ([key, value]) => key === expectedStorageKey && value === trialCredential,
      );

    await page.goto(trialUrl, { waitUntil: "networkidle" });
    await installSessionConflict(page, sessionId);
    await page.locator("[data-testid='trial-goal']").fill("Create a CLI --pattern filter command");
    await page.locator("[data-testid='trial-token']").fill(trialCredential);
    await page.locator("[data-testid='trial-executor-model']").fill(model);
    await page.locator("[data-testid='trial-planner-model']").fill(model);
    await page.locator("[data-testid='check-contract']").click();
    await page.locator("[data-testid='gate-one-card']").waitFor();
    await page.locator("[data-testid='gate-one-confirm']").check();
    await page.locator("[data-testid='launch-session']").click();
    const conflictGuidance = await page.locator(".trial-error[role='alert']").innerText();
    const conflictReconnectButton = page.locator("[data-testid='reconnect-session-link']");
    await conflictReconnectButton.waitFor();
    const conflictReconnectButtonContract = {
      accessible_name_matches:
        (await page.getByRole("button", {
          exact: true,
          name: `セッション ${sessionId} に再接続`,
        }).count()) === 1,
      name: await conflictReconnectButton.innerText(),
      tag_name: await conflictReconnectButton.evaluate((element) => element.tagName),
      type: await conflictReconnectButton.getAttribute("type"),
      visible: await conflictReconnectButton.isVisible(),
    };
    const conflictSessionQuery = new URL(page.url()).searchParams.get("session");
    const conflictDispatchCount = await page.evaluate(
      () => window.__commandagentTrialConflictInjection?.count ?? 0,
    );

    const mobile = await probeMobile(browser, server.origin, smokeCase.serverBasePath);

    const { bytes: eventBytes } = await readRunEvidence(
      executionRoot,
      sessionId,
      "events.jsonl",
    );
    await writeFile(join(outputDirectory, `${smokeCase.id}-events.jsonl`), eventBytes);
    const lifecycleUrl = new URL(trialUrl);
    lifecycleUrl.searchParams.set("session", sessionId);
    const lifecycleReconnectStart = apiCalls.length;
    await page.goto(lifecycleUrl.href, { waitUntil: "networkidle" });
    await page.locator("[data-testid='terminal-gate']").waitFor();
    const lifecycleReconnectCalls = apiCalls.slice(lifecycleReconnectStart);
    const lifecycleReconnectOnlyGets =
      lifecycleReconnectCalls.length >= 1 &&
      lifecycleReconnectCalls.every((call) => call.method === "GET");
    await page.waitForTimeout(1_000);
    await page.locator("[data-testid='close-session']").click();
    await page.locator("[data-testid='closed-session']").waitFor();
    const closedIdentityLocked = (await launchIdentityControls.count()) === 0;
    await page.locator("[data-testid='start-new-run']").click();
    const newRunStage = await page.locator(".gate-chip").innerText();
    const newRunIdentityEditable = await allEnabled(launchIdentityControls, 9);
    const previousRunCleared =
      (await page.locator("[data-testid='session-progress']").count()) === 0 &&
      (await page.locator("[data-testid='terminal-gate']").count()) === 0 &&
      (await page.locator("[data-testid='gate-one-card']").count()) === 0;
    await page.locator("[data-testid='trial-goal']").fill("Create a CLI --pattern filter command");
    await page.locator("[data-testid='trial-executor-model']").fill(model);
    await page.locator("[data-testid='trial-planner-model']").fill(model);
    await page.locator("[data-testid='check-contract']").click();
    await page.locator("[data-testid='gate-one-card']").waitFor();
    await page.locator("[data-testid='gate-one-confirm']").check();
    await page.locator("[data-testid='launch-session']").click();
    await page.locator("[data-testid='session-progress']").waitFor();
    const nextSessionId = await page.locator("[data-testid='session-progress'] h2").innerText();
    await page.locator("[data-testid='terminal-gate']").waitFor({ timeout: trialTimeoutMs });
    const nextSessionTerminalLabel = await page
      .locator("[data-testid='terminal-gate'] .verdict-card .panel-index")
      .innerText();
    const nextSessionReachedTerminal = ["GATE 3", "GATE 4"].some(
      (gate) => nextSessionTerminalLabel.toUpperCase().includes(gate),
    );
    await page.waitForTimeout(1_000);
    const apiLog = {
      schema_version: "commandagent.gui-api-smoke/v1",
      base_path: smokeCase.buildBasePath,
      denied_without_confirmation: deniedWithoutConfirmation,
      observed_calls: apiCalls,
      ten_minute_polling: pollingBudget,
      poll_recovery: {
        failure_mode: injectedFailureMode,
        injected_failure_count: injectedFailureCount,
        degraded_text: degradedMonitorText,
        connected_text: connectedMonitorText,
      },
      reconnect: {
        authorization_guidance: authorizationGuidance,
        calls: reconnectCalls,
        only_gets: reconnectOnlyGets,
      },
      session_index: {
        calls: sessionIndexCalls,
        href: sessionIndexHref,
        link_calls: sessionLinkCalls,
        link_issued_no_post: sessionLinkIssuedNoPost,
        only_gets: sessionIndexOnlyGets,
        visible_text: sessionIndexText,
      },
      terminal_poll: finalApi,
    };
    await writeFile(
      join(outputDirectory, `${smokeCase.id}-api-log.json`),
      `${JSON.stringify(apiLog, null, 2)}\n`,
    );
    const expectedNegativeConsoleErrors = consoleErrors.filter(
      (entry) =>
        entry === "Failed to load resource: the server responded with a status of 428 (Precondition Required)" ||
        entry === "Failed to load resource: the server responded with a status of 401 (Unauthorized)",
    );
    const unexpectedConsoleErrors = filterAllowedMissingMapErrors(
      consoleErrors.filter(
        (entry) => !expectedNegativeConsoleErrors.includes(entry),
      ),
    );
    const layoutChecks = [requestLayout, gateOneLayout, gateTwoLayout, terminalLayout];

    const ok =
      dashboardOk &&
      dashboardAccessible &&
      assets.status === 200 &&
      assets.headingMatches &&
      assets.titleMatches &&
      extensionCatalog.ok &&
      measurements.status === 200 &&
      measurements.headingMatches &&
      measurements.titleMatches &&
      runDetail.status === 200 &&
      runDetail.headingMatches &&
      readOnlyUi.ok &&
      runDetail.titleMatches &&
      trialResponse?.status() === 200 &&
      trialTitle === "トライアル実行指示 | CommandAgent" &&
      initialTrialFieldsEmpty &&
      emptyGoalGuidance.includes("目標を入力してください") &&
      providerModelGuidance.includes("実行モデルは自動更新されません") &&
      providerModelGuidance.includes("LM Studio") &&
      desktopTrialAlignment.aligned &&
      mobileTrialAlignment.aligned &&
      launchDisabledBeforeConfirmation &&
      gateOneCopyIsPlain &&
      gateOneHashLayoutDesktop.ok &&
      gateOneHashLayoutMobile.ok &&
      gateTwoIdentityLocked &&
      !tokenFocusAtGateTwo.focused &&
      tokenFocusAtGateTwo.stage === "実行" &&
      terminalIdentityLocked &&
      closedIdentityLocked &&
      newRunStage === "下書き" &&
      newRunIdentityEditable &&
      previousRunCleared &&
      nextSessionId !== sessionId &&
      nextSessionReachedTerminal &&
      deniedWithoutConfirmation.status === 428 &&
      pollingBudget.ok &&
      trialFeedback.ok &&
      sessionIndexLease.ok &&
      executionScroll.clearsStickyHeader &&
      terminalScroll.clearsStickyHeader &&
      finalApi.status === 200 &&
      ["gate_3", "gate_4"].includes(finalApi.body.gate) &&
      ["assurance_reason", "stop_reason", "next_action"].every((field) =>
        Object.hasOwn(finalApi.body, field)
      ) &&
      terminalHeadingIsPlain &&
      terminalText.includes("結果") &&
      terminalText.includes(finalApi.body.gate === "gate_3" ? "判定理由" : "原因") &&
      terminalText.includes("次の一手") &&
      terminalVerdictSummary.includes("最終受け入れ") &&
      terminalAssuranceSummary.length > 0 &&
      terminalStatusSummary.length > 0 &&
      eventsViewer.heading === "events.jsonl" &&
      eventsViewer.path === "events.jsonl" &&
      eventsViewer.content.includes('"event"') &&
      summaryViewer.heading === "summary.md" &&
      summaryViewer.path === "summary.md" &&
      summaryViewer.content.trim() !== "" &&
      executionRootHidden &&
      executionRootPlaceholderVisible &&
      injectedFailureCount === 1 &&
      degradedMonitorText.includes(
        injectedFailureMode === "access" ? "上流アクセス" : "プロキシまたはネットワーク",
      ) &&
      connectedMonitorText.includes("監視: 接続中") &&
      connectedMonitorText.includes("最終更新成功:") &&
      idleRuntimeText.includes("トライアル利用可") &&
      idleRuntimeText.includes("実行中なし") &&
      runningRuntimeText.includes(`実行中 ${sessionId.slice(0, 8)}`) &&
      runningHeaderLayout.ok &&
      completedRuntimeText.includes("実行中なし") &&
      sessionIndexText.includes(sessionId) &&
      sessionIndexText.includes("開始:") &&
      sessionIndexText.includes("最終更新:") &&
      sessionIndexText.includes(expectedFinalGateLabel) &&
      new URL(sessionIndexHref, trialUrl).searchParams.get("session") === sessionId &&
      sessionIndexOnlyGets &&
      sessionLinkIssuedNoPost &&
      reloadSessionQuery === sessionId &&
      reloadRestoredToken &&
      rejectedTokenRemoved &&
      authorizationGuidance.includes("Trial アクセストークン") &&
      reconnectOnlyGets &&
      tokenStayedTabScoped &&
      conflictGuidance.includes(`セッション ${sessionId} に再接続`) &&
      conflictReconnectButtonContract.accessible_name_matches &&
      conflictReconnectButtonContract.name.includes(sessionId) &&
      conflictReconnectButtonContract.name.includes("再接続") &&
      conflictReconnectButtonContract.tag_name === "BUTTON" &&
      conflictReconnectButtonContract.type === "button" &&
      conflictReconnectButtonContract.visible &&
      conflictSessionQuery === sessionId &&
      conflictDispatchCount === 1 &&
      lifecycleReconnectOnlyGets &&
      mobile.ok &&
      layoutChecks.every((check) => check.ok) &&
      expectedNegativeConsoleErrors.some((entry) => entry.includes("status of 428")) &&
      expectedNegativeConsoleErrors.some((entry) => entry.includes("status of 401")) &&
      unexpectedConsoleErrors.length === 0;
    return {
      id: smokeCase.id,
      base_path: smokeCase.buildBasePath,
      dashboard,
      shell_navigation: shellNavigation,
      links_use_base_path: linksUseBasePath,
      landing_accessibility: headingOutline,
      axe_landing: axeLanding,
      runtime_states: runtimeStates,
      pages: { assets, extension_catalog: extensionCatalog, measurements, run_detail: runDetail, trial: { status: trialResponse?.status() ?? 0, title: trialTitle } },
      issue_75: readOnlyUi,
      mobile,
      ten_minute_polling: pollingBudget,
      trial_feedback: trialFeedback,
      session_index_lease: sessionIndexLease,
      layout: {
        viewport: { width: 390, height: 844 },
        states: layoutChecks,
      },
      gate_1: {
        card_markdown_visible_text: cardMarkdownText,
        copy_is_plain_japanese: gateOneCopyIsPlain,
        empty_goal_guidance: emptyGoalGuidance,
        initial_fields_empty: initialTrialFieldsEmpty,
        launch_disabled_before_confirmation: launchDisabledBeforeConfirmation,
        provider_model_guidance: providerModelGuidance,
        api_without_confirmation_status: deniedWithoutConfirmation.status,
        control_alignment: {
          desktop_1440: desktopTrialAlignment,
          mobile_390: mobileTrialAlignment,
        },
        hash_layout: {
          desktop_1440: gateOneHashLayoutDesktop,
          mobile_390: gateOneHashLayoutMobile,
        },
        visible_text: gateOneText,
      },
      lifecycle: {
        gate_2_identity_locked: gateTwoIdentityLocked,
        gate_2_token_focus: tokenFocusAtGateTwo,
        terminal_identity_locked: terminalIdentityLocked,
        closed_identity_locked: closedIdentityLocked,
        new_run_stage: newRunStage,
        new_run_identity_editable: newRunIdentityEditable,
        previous_run_cleared: previousRunCleared,
        next_session_id: nextSessionId,
        next_session_reached_terminal: nextSessionReachedTerminal,
      },
      session: {
        id: sessionId,
        gate: finalApi.body.gate,
        status: finalApi.body.status,
        verdict: finalApi.body.verdict,
        assurance: finalApi.body.assurance,
        event_count: finalApi.body.event_count,
        events_sha256: `sha256:${createHash("sha256").update(eventBytes).digest("hex")}`,
        terminal_heading: terminalHeading,
        terminal_heading_is_plain_japanese: terminalHeadingIsPlain,
        terminal_verdict_summary: terminalVerdictSummary,
        terminal_assurance_summary: terminalAssuranceSummary,
        terminal_status_summary: terminalStatusSummary,
        mobile_stage_scroll: {
          execution: executionScroll,
          terminal: terminalScroll,
        },
        events_viewer: {
          heading: eventsViewer.heading,
          path: eventsViewer.path,
          content_bytes: Buffer.byteLength(eventsViewer.content),
          contains_event: eventsViewer.content.includes('"event"'),
        },
        summary_viewer: {
          heading: summaryViewer.heading,
          path: summaryViewer.path,
          content_bytes: Buffer.byteLength(summaryViewer.content),
        },
        execution_root_hidden: executionRootHidden,
        execution_root_placeholder_visible: executionRootPlaceholderVisible,
        terminal_visible_text: terminalText,
      },
      monitoring: {
        failure_mode: injectedFailureMode,
        injected_failure_count: injectedFailureCount,
        degraded_visible_text: degradedMonitorText,
        connected_visible_text: connectedMonitorText,
      },
      runtime_status: {
        live_region: runtimeLiveRegion,
        completed_visible_text: completedRuntimeText,
        idle_visible_text: idleRuntimeText,
        running_header_mobile_390: runningHeaderLayout,
        running_visible_text: runningRuntimeText,
      },
      session_index: {
        calls: sessionIndexCalls,
        href: sessionIndexHref,
        link_calls: sessionLinkCalls,
        link_issued_no_post: sessionLinkIssuedNoPost,
        only_gets: sessionIndexOnlyGets,
        visible_text: sessionIndexText,
      },
      reconnect: {
        reload_session_query: reloadSessionQuery,
        token_restored_after_reload: reloadRestoredToken,
        rejected_token_removed: rejectedTokenRemoved,
        authorization_guidance: authorizationGuidance,
        calls: reconnectCalls,
        only_gets: reconnectOnlyGets,
        storage_key: expectedStorageKey,
        token_stayed_tab_scoped: tokenStayedTabScoped,
        lifecycle_calls: lifecycleReconnectCalls,
        lifecycle_only_gets: lifecycleReconnectOnlyGets,
      },
      conflict_reconnect: {
        guidance: conflictGuidance,
        button: conflictReconnectButtonContract,
        session_query: conflictSessionQuery,
        intercepted_dispatches: conflictDispatchCount,
      },
      elapsed_seconds: (Date.now() - startedAt) / 1000,
      expected_negative_console_errors: expectedNegativeConsoleErrors,
      unexpected_console_errors: unexpectedConsoleErrors,
      ok,
    };
  } catch (reason) {
    const pageError = await page.locator(".trial-error[role='alert']").textContent().catch(() => null);
    const stage = await page.locator(".gate-chip").textContent().catch(() => null);
    await page
      .screenshot({
        fullPage: true,
        path: join(outputDirectory, `${smokeCase.id}-failure.png`),
      })
      .catch(() => undefined);
    throw new Error(
      `${message(reason)}\nPage diagnostics: ${JSON.stringify({ page_error: pageError, stage, url: page.url() })}`,
    );
  } finally {
    await browser.close();
    server.stop();
  }
}

async function probeReadOnlyUi(page, origin, basePath, runIndex, caseId) {
  const runSummaries = runIndex.runs;
  const measurements = await probePage(
    page,
    origin,
    basePath,
    "measurements/",
    "計測",
    "計測 | CommandAgent",
  );
  let repositoryRunEntries = [];
  try {
    repositoryRunEntries = await readdir(runsRoot, { withFileTypes: true });
  } catch (reason) {
    if (reason?.code !== "ENOENT") throw reason;
  }
  const runDirectoryNames = repositoryRunEntries
    .filter((entry) => entry.isDirectory())
    .map((entry) => entry.name)
    .sort();
  if (runSummaries.length === 0) {
    if (runIndex.total !== 0 || runDirectoryNames.length > 0) {
      throw new Error(
        `Run index returned no runs while total=${runIndex.total} and run directories exist: ${runDirectoryNames.join(", ")}`,
      );
    }
    const measurementsEmpty = await page
      .locator(".report-index")
      .innerText()
      .then((text) => text.includes("レポートが見つかりません。"));
    const runDetail = await probePage(
      page,
      origin,
      basePath,
      "runs/",
      "リポジトリ実行記録",
      "リポジトリ実行記録 | CommandAgent",
    );
    const emptyRunPicker = await page.locator(".run-picker").innerText();
    const emptyRunCount = await page.locator("[data-testid='run-index-count']").innerText();
    const emptyStateOk =
      emptyRunPicker.includes("リポジトリ実行記録なし") &&
      emptyRunPicker.includes("にリポジトリ実行記録がありません。") &&
      emptyRunCount.includes("表示件数 0 / 総数 0");
    return {
      pages: { measurements, run_detail: runDetail },
      archive_absent: {
        measurements_empty: measurementsEmpty,
        run_detail_empty: emptyStateOk,
        run_directories: runDirectoryNames.length,
      },
      ok:
        measurements.status === 200 &&
        measurements.headingMatches &&
        measurements.titleMatches &&
        runDetail.status === 200 &&
        runDetail.headingMatches &&
        runDetail.titleMatches &&
        measurementsEmpty &&
        emptyStateOk,
    };
  }
  if (runIndex.total < runSummaries.length) {
    throw new Error("Run index total is smaller than its returned runs");
  }
  const reportButtons = page.locator(".report-list button");
  await page.waitForFunction(
    () => document.querySelectorAll(".report-list button").length > 1,
  );
  const initialReportCount = await reportButtons.count();
  const selectedReportPath = await reportButtons.nth(1).locator("small").innerText();
  await reportButtons.nth(1).click();
  await page.waitForFunction(
    (path) => document.querySelector(".report-list button.active small")?.textContent === path,
    selectedReportPath,
  );
  const reportRevalidated = page.waitForResponse((response) => {
    const url = new URL(response.url());
    return response.request().method() === "GET" && url.pathname.endsWith("/api/reports");
  });
  await setDocumentVisibility(page, "hidden");
  await setDocumentVisibility(page, "visible");
  const reportResponse = await reportRevalidated;
  await reportResponse.finished();
  await page.waitForTimeout(100);
  const retainedReportPath = await page
    .locator(".report-list button.active small")
    .innerText();
  const selectionRetainedAfterVisibility = retainedReportPath === selectedReportPath;
  const reportFilter = page.locator("[data-testid='report-filter']");
  const reportFilterCount = page.locator("[data-testid='report-filter-count']");
  await reportFilter.fill(selectedReportPath);
  await page.waitForFunction(
    (path) => {
      const reports = [...document.querySelectorAll(".report-list button")];
      return reports.length === 1 && reports[0]?.querySelector("small")?.textContent === path;
    },
    selectedReportPath,
  );
  const filterMatchesPath =
    (await reportButtons.nth(0).locator("small").innerText()) === selectedReportPath;
  const filteredCountText = await reportFilterCount.innerText();
  await reportFilter.fill("__issue_185_no_match__");
  const reportNoMatchLabelVisible = await page
    .locator(".report-index .state-code", { hasText: "該当なし" })
    .isVisible();
  const emptyCountText = await reportFilterCount.innerText();
  await reportFilter.fill("");
  await page.waitForFunction(
    (count) => document.querySelectorAll(".report-list button").length === count,
    initialReportCount,
  );
  const restoredCountText = await reportFilterCount.innerText();
  const selectionRetainedAfterFilter =
    (await page.locator(".report-list button.active small").innerText()) === selectedReportPath;
  const reportFilterOk =
    filterMatchesPath &&
    filteredCountText === `1 / ${initialReportCount}` &&
    reportNoMatchLabelVisible &&
    emptyCountText === `0 / ${initialReportCount}` &&
    restoredCountText === `${initialReportCount} / ${initialReportCount}` &&
    selectionRetainedAfterFilter;
  const measurementHeadings = await page.locator("main h1, main h2, main h3").evaluateAll(
    (headings) => headings.map((heading) => ({
      level: Number(heading.tagName.slice(1)),
      text: heading.textContent ?? "",
    })),
  );
  const measurementHeadingOrderValid = measurementHeadings.every(
    (heading, index) => index === 0 || heading.level <= measurementHeadings[index - 1].level + 1,
  );
  await page.setViewportSize({ width: 390, height: 844 });
  const mapFrame = page.locator("[data-testid='measurement-map-frame']");
  await mapFrame.waitFor();
  const mobileMap = await mapFrame.evaluate((frame) => {
    const image = frame.querySelector("img");
    if (image === null) throw new Error("Measurement map image is missing");
    const frameBounds = frame.getBoundingClientRect();
    const imageBounds = image.getBoundingClientRect();
    const style = getComputedStyle(frame);
    const hasHorizontalOverflow = frame.scrollWidth > frame.clientWidth + 1;
    const hasVerticalOverflow = frame.scrollHeight > frame.clientHeight + 1;
    return {
      client_height: frame.clientHeight,
      client_width: frame.clientWidth,
      fits_single_viewport:
        frameBounds.width <= window.innerWidth && frameBounds.height <= window.innerHeight,
      fits_without_axis_scroll: !hasHorizontalOverflow && !hasVerticalOverflow,
      has_horizontal_overflow: hasHorizontalOverflow,
      has_vertical_overflow: hasVerticalOverflow,
      image_fits_frame:
        imageBounds.width <= frame.clientWidth + 1 && imageBounds.height <= frame.clientHeight + 1,
      image_height: imageBounds.height,
      image_width: imageBounds.width,
      overflow_x: style.overflowX,
      overflow_y: style.overflowY,
      scroll_height: frame.scrollHeight,
      scroll_width: frame.scrollWidth,
    };
  });
  const mobilePageFits = await page.evaluate(
    () => document.documentElement.scrollWidth <= window.innerWidth,
  );
  const fullSizeHref = await page.locator(".map-source-link").getAttribute("href");
  await page.screenshot({
    fullPage: true,
    path: join(outputDirectory, `${caseId}-measurements-mobile.png`),
  });

  await page.setViewportSize({ width: 1440, height: 1050 });
  const runDetail = await probePage(
    page,
    origin,
    basePath,
    "runs/",
    "リポジトリ実行記録",
    "リポジトリ実行記録 | CommandAgent",
  );
  await page.waitForFunction(
    () => document.querySelectorAll("#run-select option:not([value=''])").length > 0,
  );
  const unselectedText = await page.locator(".run-document").innerText();
  const displayedOptions = await page.locator("#run-select option:not([value=''])").evaluateAll(
    (options) => options.map((option) => ({ text: option.textContent ?? "", value: option.value })),
  );
  const expectedOptions = await page.evaluate((runs) => {
    const formatter = new Intl.DateTimeFormat("ja-JP", {
      dateStyle: "medium",
      timeStyle: "short",
    });
    const normalizedEnumValue = (value) => value.trim().toLowerCase().replace(/[\s-]+/g, "_");
    const repositoryRunStatusLabel = (state, statusText) => {
      if (state === "pass") return "成功";
      if (state === "fail") return "失敗";
      if (state === "pending") {
        return normalizedEnumValue(statusText) === "recorded" ? "記録あり" : "進行中";
      }
      return normalizedEnumValue(statusText) === "not_recorded" ? "未記録" : "判定不能";
    };
    return runs.map((run) => {
      const date = run.modified_epoch_seconds === 0
        ? "時刻不明"
        : formatter.format(new Date(run.modified_epoch_seconds * 1000));
      const status = repositoryRunStatusLabel(run.state, run.status_text);
      return { text: `${date} — ${status} — ${run.id}`, value: run.id };
    });
  }, runSummaries);
  const optionsIncludeDatesAndStatus =
    JSON.stringify(displayedOptions) === JSON.stringify(expectedOptions);
  const indexCountText = await page.locator("[data-testid='run-index-count']").innerText();
  const expectedIndexCountText = `表示件数 ${runSummaries.length} / 総数 ${runIndex.total}`;
  const indexedRunIds = new Set(runSummaries.map((run) => run.id));
  const omittedRunId = runDirectoryNames
    .filter((name) => !indexedRunIds.has(name))
    .at(0);
  if (runIndex.total > runSummaries.length && omittedRunId === undefined) {
    throw new Error("Run index reports omitted runs but no omitted run directory was found");
  }
  const firstRunId = runSummaries[0]?.id ?? "";
  if (firstRunId === "") throw new Error("Run detail probe requires at least one run");
  const filterInput = page.locator("#run-filter");
  await filterInput.fill("__issue_75_no_match__");
  const noMatchLabelVisible = await page
    .locator(".run-picker .state-code", { hasText: "該当なし" })
    .isVisible();
  await filterInput.fill(firstRunId);
  const filteredOptions = await page.locator("#run-select option:not([value=''])").evaluateAll(
    (options) => options.map((option) => ({ text: option.textContent ?? "", value: option.value })),
  );
  const filterMatchesId =
    filteredOptions.length === 1 && filteredOptions[0]?.value === firstRunId;
  await page.locator("#run-select").selectOption(firstRunId);
  await page.locator(".document-viewer").waitFor();

  const content = page.locator("[data-testid='document-content']");
  const toggle = page.locator("[data-testid='document-wrap-toggle']");
  const sourceLink = page.locator("[data-testid='document-source-link']");
  const sourceHref = await sourceLink.getAttribute("href");
  const sourceTarget = await sourceLink.getAttribute("target");
  const sourceLinkPresent =
    sourceHref?.endsWith(`/api/runs/${encodeURIComponent(firstRunId)}`) === true &&
    sourceTarget === "_blank";
  const initialClass = await content.getAttribute("class");
  const initialPressed = await toggle.getAttribute("aria-pressed");
  await toggle.click();
  await page.waitForFunction(
    () => document.querySelector("[data-testid='document-content']")
      ?.classList.contains("document-content--unwrapped"),
  );
  const toggledClass = await content.getAttribute("class");
  const toggledPressed = await toggle.getAttribute("aria-pressed");
  await toggle.click();
  await page.waitForFunction(
    () => document.querySelector("[data-testid='document-content']")
      ?.classList.contains("document-content--wrapped"),
  );
  const restoredClass = await content.getAttribute("class");
  const restoredPressed = await toggle.getAttribute("aria-pressed");
  const wrapToggle = {
    classes_switch:
      initialClass === "document-content--wrapped" &&
      toggledClass === "document-content--unwrapped" &&
      restoredClass === "document-content--wrapped",
    initial_class: initialClass,
    initial_pressed: initialPressed,
    restored_class: restoredClass,
    restored_pressed: restoredPressed,
    toggled_class: toggledClass,
    toggled_pressed: toggledPressed,
  };
  let directLookup = {
    available: false,
    id: null,
    mobile_id_fits: true,
    opened: true,
    selected_id_visible: true,
  };
  if (omittedRunId !== undefined) {
    await filterInput.fill(omittedRunId);
    const directResponse = page.waitForResponse((response) => {
      const url = new URL(response.url());
      return response.request().method() === "GET" &&
        url.pathname.endsWith(`/api/runs/${encodeURIComponent(omittedRunId)}`);
    });
    await page.locator("[data-testid='run-direct-open']").click();
    await directResponse;
    await page.locator(".run-document .document-viewer").waitFor();
    const selectedId = page.locator("[data-testid='run-selected-id']");
    const selectedIdText = await selectedId.innerText();
    const selectedOptionValue = await page.locator("#run-select").inputValue();
    await page.setViewportSize({ width: 390, height: 844 });
    const mobileId = await selectedId.evaluate((output) => ({
      client_width: output.clientWidth,
      fits: output.scrollWidth <= output.clientWidth,
      scroll_width: output.scrollWidth,
    }));
    const mobileRunPageFits = await page.evaluate(
      () => document.documentElement.scrollWidth <= window.innerWidth,
    );
    directLookup = {
      available: true,
      id: omittedRunId,
      mobile_id_fits: mobileId.fits && mobileRunPageFits,
      opened: selectedOptionValue === omittedRunId,
      selected_id_visible: selectedIdText.includes(omittedRunId),
    };
    await page.screenshot({
      fullPage: true,
      path: join(outputDirectory, `${caseId}-run-detail-mobile-id.png`),
    });
    await page.setViewportSize({ width: 1440, height: 1050 });
  }
  await page.screenshot({
    fullPage: true,
    path: join(outputDirectory, `${caseId}-run-detail.png`),
  });
  const requestOwnership = await probeRunSelectionOwnership(page, runSummaries);

  const fullSizeLinkPresent = fullSizeHref?.endsWith("/api/maps/score-time.svg") ?? false;
  const unselectedHasNoRecords = !unselectedText.includes("NO RECORDS");
  return {
    pages: { measurements, run_detail: runDetail },
    measurement_selection: {
      after_visibility: retainedReportPath,
      before_visibility: selectedReportPath,
      heading_order_valid: measurementHeadingOrderValid,
      headings: measurementHeadings,
      selection_retained_after_visibility: selectionRetainedAfterVisibility,
    },
    report_filter: {
      count_restored: restoredCountText === `${initialReportCount} / ${initialReportCount}`,
      empty_count: emptyCountText,
      filter_matches_path: filterMatchesPath,
      filtered_count: filteredCountText,
      initial_count: initialReportCount,
      no_match_label_visible: reportNoMatchLabelVisible,
      selection_retained_after_filter: selectionRetainedAfterFilter,
    },
    run_selection: {
      count: indexCountText,
      count_matches_index_total: indexCountText === expectedIndexCountText,
      direct_lookup: directLookup,
      displayed_options: displayedOptions.length,
      expected_options: expectedOptions.length,
      filter_matches_id: filterMatchesId,
      no_records_label_absent: unselectedHasNoRecords,
      no_match_label_visible: noMatchLabelVisible,
      options_include_dates_and_status: optionsIncludeDatesAndStatus,
      request_ownership: requestOwnership,
    },
    source_link: {
      href: sourceHref,
      opens_new_tab: sourceTarget === "_blank",
      present: sourceLinkPresent,
    },
    wrap_toggle: wrapToggle,
    mobile_map: {
      ...mobileMap,
      full_size_href: fullSizeHref,
      full_size_link_present: fullSizeLinkPresent,
      page_fits_viewport: mobilePageFits,
      viewport_width: 390,
    },
    ok:
      measurements.status === 200 &&
      measurements.headingMatches &&
      measurements.titleMatches &&
      selectionRetainedAfterVisibility &&
      reportFilterOk &&
      measurementHeadingOrderValid &&
      runDetail.status === 200 &&
      runDetail.headingMatches &&
      runDetail.titleMatches &&
      unselectedHasNoRecords &&
      noMatchLabelVisible &&
      filterMatchesId &&
      indexCountText === expectedIndexCountText &&
      directLookup.opened &&
      directLookup.selected_id_visible &&
      directLookup.mobile_id_fits &&
      optionsIncludeDatesAndStatus &&
      requestOwnership.ok &&
      sourceLinkPresent &&
      wrapToggle.classes_switch &&
      initialPressed === "true" &&
      toggledPressed === "false" &&
      restoredPressed === "true" &&
      mobileMap.fits_single_viewport &&
      mobileMap.fits_without_axis_scroll &&
      mobileMap.image_fits_frame &&
      mobileMap.overflow_x === "hidden" &&
      mobileMap.overflow_y === "hidden" &&
      mobilePageFits &&
      fullSizeLinkPresent,
  };
}

async function probeRunSelectionOwnership(page, runSummaries) {
  const runIds = runSummaries.slice(0, 3).map((run) => run.id);
  if (runIds.length < 3) {
    throw new Error("Run selection ownership probe requires at least three runs");
  }
  const [, supersededRunId, currentRunId] = runIds;
  const supersededRelease = deferred();
  const currentRelease = deferred();
  const supersededStarted = deferred();
  const currentStarted = deferred();
  const releases = new Map([
    [supersededRunId, supersededRelease],
    [currentRunId, currentRelease],
  ]);
  const starts = new Map([
    [supersededRunId, supersededStarted],
    [currentRunId, currentStarted],
  ]);
  const routePattern = "**/api/runs/*";
  const routeHandler = async (route) => {
    const pathname = new URL(route.request().url()).pathname;
    const marker = "/api/runs/";
    const markerIndex = pathname.lastIndexOf(marker);
    const encodedId = markerIndex === -1 ? "" : pathname.slice(markerIndex + marker.length);
    if (encodedId.includes("/")) {
      await route.continue();
      return;
    }
    const id = decodeURIComponent(encodedId);
    const release = releases.get(id);
    if (release === undefined) {
      await route.continue();
      return;
    }
    starts.get(id)?.resolve();
    await release.promise;
    await route.fulfill({
      contentType: "application/json",
      status: 200,
      body: JSON.stringify({
        id,
        acceptance_path: "acceptance.md",
        acceptance: `# RUN SWITCH ${id}`,
        evidence: [{ id: "evidence.log", path: "evidence.log", size_bytes: 1 }],
      }),
    }).catch(() => undefined);
  };

  await page.route(routePattern, routeHandler);
  try {
    await page.locator("#run-filter").fill("");
    await page.locator("#run-select").selectOption(supersededRunId);
    await supersededStarted.promise;
    await page.locator("#run-select").selectOption(currentRunId);
    await currentStarted.promise;
    await page.waitForTimeout(50);

    const pendingSelection = {
      evidence_list_count: await page.locator(".evidence-list").count(),
      loading_visible: await page.locator(".run-document [role='status']").isVisible(),
      viewer_count: await page.locator(".run-document .document-viewer").count(),
    };

    currentRelease.resolve();
    await page.waitForFunction(
      (markerText) =>
        document.querySelector("[data-testid='document-content']")?.textContent?.includes(markerText),
      `RUN SWITCH ${currentRunId}`,
    );
    const currentContent = await page.locator("[data-testid='document-content']").innerText();

    await page.locator("#run-select").selectOption("");
    await page.waitForFunction(
      () =>
        [...document.querySelectorAll(".run-document .state-code")]
          .some((node) => node.textContent === "実行未選択"),
    );
    const emptySelection = {
      empty_selection_cleared:
        (await page.locator(".evidence-list").count()) === 0 &&
        (await page.locator(".run-document .document-viewer").count()) === 0,
      evidence_list_count: await page.locator(".evidence-list").count(),
      viewer_count: await page.locator(".run-document .document-viewer").count(),
    };

    const currentRunWon =
      currentContent.includes(`RUN SWITCH ${currentRunId}`) &&
      !currentContent.includes(`RUN SWITCH ${supersededRunId}`);
    return {
      current_run_won: currentRunWon,
      empty_selection: emptySelection,
      pending_selection: pendingSelection,
      ok:
        pendingSelection.loading_visible &&
        pendingSelection.viewer_count === 0 &&
        pendingSelection.evidence_list_count === 0 &&
        currentRunWon &&
        emptySelection.empty_selection_cleared,
    };
  } finally {
    supersededRelease.resolve();
    currentRelease.resolve();
    await page.unroute(routePattern, routeHandler);
  }
}

async function probeTrialComposeRegression(browser, origin, basePath) {
  const page = await browser.newPage({ viewport: { width: 1200, height: 900 } });
  const discoveredModels = {
    "lm-studio": ["lm-studio-planner-model", "lm-studio-second-model"],
    ollama: ["ollama-executor-model", "ollama-second-model"],
  };
  const fixSelector = "synthetic-fix-only@1.0.0";
  const investigateSelector = "synthetic-investigate-only@1.0.0";
  const providerRequests = [];
  try {
    await page.route("**/api/provider-models?*", async (route) => {
      const provider = new URL(route.request().url()).searchParams.get("provider");
      providerRequests.push(provider);
      const candidates = discoveredModels[provider];
      if (candidates !== undefined) {
        await route.fulfill({
          body: JSON.stringify(candidates),
          contentType: "application/json",
          status: 200,
        });
      } else {
        await route.fulfill({
          body: JSON.stringify({ code: "synthetic_discovery_failure" }),
          contentType: "application/json",
          status: 503,
        });
      }
    });
    await page.route("**/api/packs", async (route) => {
      const response = await route.fetch();
      const packs = await response.json();
      packs.push({
        expected_hash: "sha256:synthetic-fix-only",
        conformance_ok: true,
        has_assist: true,
        has_eval: true,
        hash_matches_pin: true,
        id: "synthetic-fix-only",
        intent: "fix",
        observed_hash: "sha256:synthetic-fix-only",
        path: "synthetic/synthetic-fix-only/1.0.0",
        pin: "sha256:synthetic-fix-only",
        profile: "nextjs",
        retired: false,
        shadowing_repository: false,
        source: "local",
        source_label: "ローカル（合成テスト）",
        trial_eligible: true,
        version: "1.0.0",
        warning: null,
      });
      packs.push({
        expected_hash: "sha256:synthetic-investigate-only",
        conformance_ok: true,
        has_assist: true,
        has_eval: true,
        hash_matches_pin: true,
        id: "synthetic-investigate-only",
        intent: "investigate",
        observed_hash: "sha256:synthetic-investigate-only",
        path: "synthetic/synthetic-investigate-only/1.0.0",
        pin: "sha256:synthetic-investigate-only",
        profile: "data",
        retired: false,
        shadowing_repository: false,
        source: "local",
        source_label: "ローカル（合成テスト）",
        trial_eligible: true,
        version: "1.0.0",
        warning: null,
      });
      await route.fulfill({ response, json: packs });
    });
    await page.route("**/api/pack-options", async (route) => {
      const response = await route.fetch();
      const options = await response.json();
      options.packs.push({
        hash: "sha256:synthetic-fix-only",
        id: "synthetic-fix-only",
        intent: "fix",
        point: "synthetic-fix",
        profile: "nextjs",
        source: "local",
        source_label: "ローカル（合成テスト）",
        version: "1.0.0",
      });
      options.packs.push({
        hash: "sha256:synthetic-investigate-only",
        id: "synthetic-investigate-only",
        intent: "investigate",
        point: "synthetic-investigate",
        profile: "data",
        source: "local",
        source_label: "ローカル（合成テスト）",
        version: "1.0.0",
      });
      await route.fulfill({ response, json: options });
    });
    await page.route("**/api/session-proposals", async (route) => {
      const request = route.request();
      const body = request.postDataJSON();
      if (body.goal === ambiguousNextjsGoal && body.intent === undefined) {
        await route.fulfill({
          contentType: "application/json",
          status: 422,
          body: JSON.stringify({
            code: "trial_intent_ambiguous",
            error:
              "Gate 1 requires one deterministic registered route; candidates: nextjs × create × Quiz; nextjs × fix × compile_error_fix",
          }),
        });
        return;
      }
      if (body.goal === ambiguousNextjsGoal && body.intent === "create") {
        const proposal = syntheticProposal();
        await route.fulfill({
          contentType: "application/json",
          status: 200,
          body: JSON.stringify({
            ...proposal,
            card_hash: `sha256:${"4".repeat(64)}`,
            card_markdown:
              "# Synthetic Gate 1\n\n- 作業種別: Web アプリ × unknown (unknown)\n- 全必須チェックに合格した実行: 0件中0件 (未計測)\n- 類似実行の平均所要時間: 未計測",
            identity: {
              ...proposal.identity,
              request: body.goal,
              profile: "nextjs",
              intent: "create",
              task_family: "unknown",
              band_full: 0,
              band_denominator: 0,
              band_rate: "未計測",
              band_arm: "未計測",
              band_measurement: "未計測",
              band_source: "未計測",
            },
            price: {
              duration_n: 0,
              average_duration_seconds: null,
              cost_n: 0,
              average_cost_usd: null,
              source: "未計測",
            },
          }),
        });
        return;
      }
      if (body.intent !== "fix") {
        await route.continue();
        return;
      }
      const proposal = syntheticProposal();
      await route.fulfill({
        contentType: "application/json",
        status: 200,
        body: JSON.stringify({
          ...proposal,
          card_hash: `sha256:${"5".repeat(64)}`,
          card_markdown: `# Synthetic Gate 1\n\n- 作業種別: Web アプリ × 既存機能を修正 (fix)\n- Plan 実行総数の上限: ${1 + body.recovery_plan_auto_runs} 回\n- 時間・コストの上限目安: 単一 Plan 実行の最大 ${1 + body.recovery_plan_auto_runs} 倍`,
          identity: {
            ...proposal.identity,
            request: body.goal,
            profile: "nextjs",
            intent: "fix",
            task_family: "compile_error_fix",
            recovery_plan_auto_runs: body.recovery_plan_auto_runs,
          },
        }),
      });
    });

    const prefix = displayBasePath(basePath);
    await page.goto(new URL(`${prefix}assets/`, origin).href, { waitUntil: "networkidle" });
    await page.locator("#asset-tab-packs").click();
    const incompatibleRow = page
      .locator("[data-testid='extension-pack-row']")
      .filter({ hasText: fixSelector });
    await incompatibleRow.waitFor();
    const fixCatalogLinkVisible =
      (await incompatibleRow.locator("[data-testid='pack-trial-link']").count()) === 1;

    const trialUrl = new URL(`${prefix}try/`, origin);
    trialUrl.searchParams.set("pack", fixSelector);
    await page.goto(trialUrl.href, { waitUntil: "networkidle" });
    await page.waitForFunction(
      (selector) =>
        document.querySelector("[data-testid='trial-pack']")?.value === selector &&
        document.querySelector("[data-testid='trial-intent']")?.value === "fix",
      fixSelector,
    );
    const roleLayouts = await probeTrialRoleLayouts(page);
    const intentOptions = await page.locator("[data-testid='trial-intent'] option").evaluateAll(
      (options) => options.map((option) => ({ label: option.textContent, value: option.value })),
    );
    const compatibleFixOptions = await page.locator("[data-testid='trial-pack'] option").evaluateAll(
      (options) => options.map((option) => option.value),
    );
    const fixPack = {
      selected_value: await page.locator("[data-testid='trial-pack']").inputValue(),
      profile: await page.locator("[data-testid='trial-profile']").inputValue(),
      intent: await page.locator("[data-testid='trial-intent']").inputValue(),
    };
    await page.locator("[data-testid='trial-intent']").selectOption("investigate");
    const intentChangeClearedPack =
      await page.locator("[data-testid='trial-pack']").inputValue() === "";
    await page.locator("[data-testid='trial-profile']").selectOption("data");
    await page.locator(`[data-testid='trial-pack'] option[value='${investigateSelector}']`).waitFor({
      state: "attached",
    });
    const compatibleInvestigateOptions = await page
      .locator("[data-testid='trial-pack'] option")
      .evaluateAll((options) => options.map((option) => option.value));
    await page.locator("[data-testid='trial-pack']").selectOption(investigateSelector);
    await page.locator("[data-testid='trial-profile']").selectOption("nextjs");
    const profileChangeClearedPack =
      await page.locator("[data-testid='trial-pack']").inputValue() === "";

    const intentControl = page.locator("[data-testid='trial-intent']");
    await intentControl.selectOption("");
    await page.locator("[data-testid='trial-goal']").fill(ambiguousNextjsGoal);
    await page.locator("[data-testid='trial-token']").fill(trialCredential);
    await page.locator("[data-testid='trial-executor-model']").fill(discoveredModels.ollama[0]);
    await page.locator("[data-testid='trial-planner-model']").fill(discoveredModels.ollama[0]);
    const ambiguityResponsePromise = page.waitForResponse((response) => {
      const url = new URL(response.url());
      return response.request().method() === "POST" && url.pathname.endsWith("/api/session-proposals");
    });
    await page.locator("[data-testid='check-contract']").click();
    const ambiguityResponse = await ambiguityResponsePromise;
    const ambiguityAlert = page.locator(".trial-compose > .trial-error[role='alert']");
    await ambiguityAlert.waitFor();
    const ambiguityGuidance = await ambiguityAlert.innerText();
    const ambiguityAlertRole = await ambiguityAlert.getAttribute("role");
    await intentControl.focus();
    const intentControlKeyboardFocusable = await intentControl.evaluate(
      (control) => document.activeElement === control,
    );
    await intentControl.selectOption("create");
    const retryResponsePromise = page.waitForResponse((response) => {
      const url = new URL(response.url());
      return response.request().method() === "POST" && url.pathname.endsWith("/api/session-proposals");
    });
    await page.locator("[data-testid='check-contract']").click();
    const retryResponse = await retryResponsePromise;
    const retryCard = await page.locator("[data-testid='gate-one-card-markdown']").innerText();
    const intentAmbiguity = {
      alert_role: ambiguityAlertRole,
      automatic_status: ambiguityResponse.status(),
      guidance: ambiguityGuidance,
      intent_control_keyboard_focusable: intentControlKeyboardFocusable,
      retry_status: retryResponse.status(),
      retry_card: retryCard,
      ok:
        ambiguityResponse.status() === 422 &&
        ambiguityGuidance.includes("実行目的を自動判定できませんでした") &&
        ambiguityGuidance.includes("新しいアプリを開発する場合は「実行目的」で「作成」を選択") &&
        ambiguityGuidance.includes("既存アプリを修正する場合は「修正」を選択") &&
        ambiguityGuidance.includes("詳細: Gate 1 requires one deterministic registered route; candidates:") &&
        ambiguityAlertRole === "alert" &&
        intentControlKeyboardFocusable &&
        retryResponse.status() === 200 &&
        retryCard.includes("unknown (unknown)") &&
        retryCard.includes("未計測"),
    };
    await page.locator("[data-testid='gate-one-edit']").click();

    const executorDatalist = page.locator("#trial-executor-provider-model-options option");
    const plannerDatalist = page.locator("#trial-planner-provider-model-options option");
    const executor = page.locator("[data-testid='trial-executor-model']");
    const planner = page.locator("[data-testid='trial-planner-model']");
    await executorDatalist.first().waitFor({ state: "attached" });
    await planner.fill("planner-model-preserved");
    await page.locator("[data-testid='trial-planner-provider']").selectOption("lm-studio");
    const plannerProviderChangePreservedModel =
      await planner.inputValue() === "planner-model-preserved";
    await page.waitForFunction(
      (expected) =>
        JSON.stringify(
          [...document.querySelectorAll("#trial-planner-provider-model-options option")]
            .map((option) => option.value),
        ) === JSON.stringify(expected),
      discoveredModels["lm-studio"],
    );
    const candidateValues = {
      executor: await executorDatalist.evaluateAll((options) =>
        options.map((option) => option.value),
      ),
      planner: await plannerDatalist.evaluateAll((options) =>
        options.map((option) => option.value),
      ),
    };
    const inputLists = {
      executor: await executor.getAttribute("list"),
      planner: await planner.getAttribute("list"),
    };
    await executor.fill("unknown-local-model");
    await planner.fill("unknown-local-model");
    const unknownWarnings = {
      executor: await page.locator("[data-testid='trial-executor-model-warning']").innerText(),
      planner: await page.locator("[data-testid='trial-planner-model-warning']").innerText(),
    };
    await executor.fill(discoveredModels.ollama[0]);
    await planner.fill(discoveredModels["lm-studio"][0]);
    const exactCandidatesClearWarnings =
      (await page.locator("[data-testid$='-model-warning']").count()) === 0;

    const thinkControl = page.locator("[data-testid='trial-think']");
    await thinkControl.selectOption("medium");
    await page.locator("[data-testid='trial-provider']").selectOption("openai");
    await page.waitForFunction(
      () => document.querySelectorAll("#trial-executor-provider-model-options option").length === 0,
    );
    const providerChangesPreserveModels =
      plannerProviderChangePreservedModel &&
      await executor.inputValue() === discoveredModels.ollama[0] &&
      await planner.inputValue() === discoveredModels["lm-studio"][0];
    await executor.fill("manual-fallback-model");
    const cloudProviderAllowsManualEntry =
      (await page.locator("[data-testid$='-model-warning']").count()) === 0;
    const thinkClearedWithoutOllama =
      await thinkControl.isDisabled() && await thinkControl.inputValue() === "";
    const plannerCandidatesStayScoped =
      JSON.stringify(await plannerDatalist.evaluateAll((options) =>
        options.map((option) => option.value),
      )) === JSON.stringify(discoveredModels["lm-studio"]);
    const cloudProviderSkippedDiscovery = !providerRequests.includes("openai");

    await page.locator("[data-testid='trial-profile']").selectOption("nextjs");
    await page.locator("[data-testid='trial-intent']").selectOption("fix");
    await page.locator("[data-testid='trial-goal']").fill("Create a fix for the Next.js compile error");
    const workingDirectory = page.locator("[data-testid='trial-working-directory']");
    await workingDirectory.fill("projects/alpha");
    const recoveryControl = page.locator("[data-testid='trial-recovery-plan-auto-runs']");
    await recoveryControl.fill("3");
    await page.locator("[data-testid='trial-token']").fill(trialCredential);
    const requestPromise = page.waitForRequest((request) => {
      const url = new URL(request.url());
      return request.method() === "POST" && url.pathname.endsWith("/api/session-proposals");
    });
    const responsePromise = page.waitForResponse((response) => {
      const url = new URL(response.url());
      return response.request().method() === "POST" && url.pathname.endsWith("/api/session-proposals");
    });
    await page.locator("[data-testid='check-contract']").click();
    const [explicitRequest, explicitResponse] = await Promise.all([
      requestPromise,
      responsePromise,
    ]);
    const explicitBody = explicitRequest.postDataJSON();
    const explicitGateOne = await page.locator("[data-testid='gate-one-card-markdown']").innerText();
    await page.locator("[data-testid='gate-one-confirm']").check();
    await page.locator("[data-testid='gate-one-edit']").click();
    const workingDirectoryEditPreservedAndDiscardedConfirmation =
      await workingDirectory.inputValue() === "projects/alpha" &&
      (await page.locator("[data-testid='gate-one-card-markdown']").count()) === 0;
    await workingDirectory.fill("projects/beta");
    await workingDirectory.fill("");
    await recoveryControl.fill("4");
    await page.locator("[data-testid='trial-profile']").selectOption("python-cli");
    await page.locator("[data-testid='trial-intent']").selectOption("");
    await page.locator("[data-testid='trial-goal']").fill("Create a CLI --pattern filter command");
    const automaticRequestPromise = page.waitForRequest((request) => {
      const url = new URL(request.url());
      return request.method() === "POST" && url.pathname.endsWith("/api/session-proposals");
    });
    const automaticResponsePromise = page.waitForResponse((response) => {
      const url = new URL(response.url());
      return response.request().method() === "POST" && url.pathname.endsWith("/api/session-proposals");
    });
    await page.locator("[data-testid='check-contract']").click();
    const [automaticRequest, automaticResponse] = await Promise.all([
      automaticRequestPromise,
      automaticResponsePromise,
    ]);
    const proposalBody = automaticRequest.postDataJSON();
    const automaticGateOne = await page.locator("[data-testid='gate-one-card-markdown']").innerText();
    const confirmationReset = !(await page.locator("[data-testid='gate-one-confirm']").isChecked());
    const intentSelectionOk =
      JSON.stringify(intentOptions) === JSON.stringify([
        { label: "自動判定", value: "" },
        { label: "作成", value: "create" },
        { label: "修正", value: "fix" },
        { label: "調査", value: "investigate" },
      ]);
    const compatibleIntentPacks =
      fixPack.selected_value === fixSelector &&
      fixPack.profile === "nextjs" &&
      fixPack.intent === "fix" &&
      compatibleFixOptions.includes(fixSelector) &&
      !compatibleFixOptions.includes(investigateSelector) &&
      compatibleInvestigateOptions.includes(investigateSelector) &&
      !compatibleInvestigateOptions.includes(fixSelector) &&
      intentChangeClearedPack &&
      profileChangeClearedPack;
    const explicitIntentFrozen =
      explicitBody.intent === "fix" &&
      explicitBody.working_directory === "projects/alpha" &&
      explicitBody.pack === null &&
      explicitBody.recovery_plan_auto_runs === 3 &&
      explicitResponse.status() === 200 &&
      explicitGateOne.includes("修正 (fix)") &&
      explicitGateOne.includes("Plan 実行総数の上限: 4 回") &&
      explicitGateOne.includes("単一 Plan 実行の最大 4 倍");
    const automaticIntentCompatible =
      !("intent" in proposalBody) &&
      !("working_directory" in proposalBody) &&
      proposalBody.pack === null &&
      proposalBody.recovery_plan_auto_runs === 4 &&
      automaticResponse.status() === 200 &&
      automaticGateOne.includes("新しい機能を作成 (create)") &&
      automaticGateOne.includes("Plan 実行総数の上限: 5 回") &&
      automaticGateOne.includes("単一 Plan 実行の最大 5 倍") &&
      confirmationReset;
    const providersSeparated =
      proposalBody.provider === "openai" &&
      proposalBody.planner_provider === "lm-studio";
    const omittedThinkPreserved = proposalBody.think === null;

    return {
      cloud_provider_skipped_discovery: cloudProviderSkippedDiscovery,
      discovered_candidates: candidateValues,
      exact_candidates_clear_warnings: exactCandidatesClearWarnings,
      cloud_provider_allows_manual_entry: cloudProviderAllowsManualEntry,
      automatic_intent_compatible: automaticIntentCompatible,
      compatible_intent_packs: compatibleIntentPacks,
      confirmation_reset: confirmationReset,
      explicit_intent_frozen: explicitIntentFrozen,
      fix_catalog_link_visible: fixCatalogLinkVisible,
      fix_pack: fixPack,
      intent_ambiguity: intentAmbiguity,
      intent_options: intentOptions,
      input_lists: inputLists,
      proposal_pack: proposalBody.pack,
      proposal_provider: proposalBody.provider,
      proposal_planner_provider: proposalBody.planner_provider,
      proposal_think: proposalBody.think,
      proposal_recovery_plan_auto_runs: proposalBody.recovery_plan_auto_runs,
      proposal_status: automaticResponse.status(),
      provider_requests: providerRequests,
      provider_changes_preserve_models: providerChangesPreserveModels,
      providers_separated: providersSeparated,
      role_layouts: roleLayouts,
      think_cleared_without_ollama: thinkClearedWithoutOllama,
      planner_candidates_stay_scoped: plannerCandidatesStayScoped,
      working_directory_edit_preserved_and_discarded_confirmation:
        workingDirectoryEditPreservedAndDiscardedConfirmation,
      unknown_warnings: unknownWarnings,
      ok:
        fixCatalogLinkVisible &&
        intentAmbiguity.ok &&
        intentSelectionOk &&
        compatibleIntentPacks &&
        explicitIntentFrozen &&
        automaticIntentCompatible &&
        JSON.stringify(candidateValues.executor) === JSON.stringify(discoveredModels.ollama) &&
        JSON.stringify(candidateValues.planner) === JSON.stringify(discoveredModels["lm-studio"]) &&
        inputLists.executor === "trial-executor-provider-model-options" &&
        inputLists.planner === "trial-planner-provider-model-options" &&
        unknownWarnings.executor.includes("取得済みの候補にありません") &&
        unknownWarnings.planner.includes("取得済みの候補にありません") &&
        exactCandidatesClearWarnings &&
        cloudProviderAllowsManualEntry &&
        plannerCandidatesStayScoped &&
        providerChangesPreserveModels &&
        providersSeparated &&
        roleLayouts.ok &&
        thinkClearedWithoutOllama &&
        workingDirectoryEditPreservedAndDiscardedConfirmation &&
        omittedThinkPreserved &&
        cloudProviderSkippedDiscovery,
    };
  } finally {
    await page.close();
  }
}

async function probeTrialFeedback(browser, origin, basePath) {
  const page = await browser.newPage({ viewport: { width: 390, height: 844 } });
  const sessionId = "0198b9c8-fab8-7000-8000-000000000069";
  const startedEpochSeconds = Date.parse("2026-08-16T00:00:00Z") / 1_000;
  const userGoal = "Synthetic Gate 2 feedback probe";
  const sessionRequests = [];
  let phaseTotal = 0;
  let terminalOutcome = "running";
  let legacyResponse = false;
  let contractMismatch = false;
  const pageErrors = [];
  try {
    page.on("pageerror", (error) => pageErrors.push(message(error)));
    await page.addInitScript(() => {
      Object.defineProperty(document, "hidden", { configurable: true, get: () => true });
      const storageKey = "commandagent-smoke-completion-notifications";
      try {
        window.__commandagentCompletionNotifications = JSON.parse(
          sessionStorage.getItem(storageKey) ?? "[]",
        );
      } catch {
        window.__commandagentCompletionNotifications = [];
      }
      class CompletionNotification {
        static permission = "granted";
        constructor(title, options = {}) {
          window.__commandagentCompletionNotifications.push({ body: options.body ?? "", title });
          sessionStorage.setItem(
            storageKey,
            JSON.stringify(window.__commandagentCompletionNotifications),
          );
        }
      }
      Object.defineProperty(window, "Notification", {
        configurable: true,
        value: CompletionNotification,
      });
    });
    await page.clock.install({ time: new Date("2026-08-16T00:00:00Z") });
    await page.route("**/api/**", async (route) => {
      const request = route.request();
      const pathname = new URL(request.url()).pathname;
      if (pathname.includes("/api/sessions")) {
        sessionRequests.push({ method: request.method(), pathname });
      }
      if (pathname.endsWith("/api/runtime-status") && contractMismatch) {
        const response = await route.fetch();
        const runtime = await response.json();
        await route.fulfill({
          response,
          json: { ...runtime, gui_contract_version: "stale-gui-server-contract" },
        });
        return;
      }
      if (pathname.endsWith("/api/trial-workspace")) {
        await route.fulfill({
          contentType: "application/json",
          status: 200,
          body: JSON.stringify({ status: "idle" }),
        });
        return;
      }
      if (pathname.endsWith("/api/session-proposals") && request.method() === "POST") {
        await route.fulfill({
          contentType: "application/json",
          status: 200,
          body: JSON.stringify(syntheticFeedbackProposal()),
        });
        return;
      }
      if (pathname.endsWith("/api/sessions") && request.method() === "POST") {
        await route.fulfill({
          contentType: "application/json",
          status: 202,
          body: JSON.stringify({
            id: sessionId,
            started_epoch_seconds: startedEpochSeconds,
            gate: "gate_2",
            status: "starting",
            events_path: `.commandagent/runs/${sessionId}/events.jsonl`,
          }),
        });
        return;
      }
      if (pathname.endsWith(`/api/sessions/${sessionId}`) && request.method() === "GET") {
        const session = syntheticFeedbackSession(
          sessionId,
          phaseTotal,
          terminalOutcome,
          startedEpochSeconds,
        );
        if (legacyResponse) delete session.identity;
        await route.fulfill({
          contentType: "application/json",
          status: 200,
          body: JSON.stringify(session),
        });
        return;
      }
      await route.continue();
    });

    const prefix = displayBasePath(basePath);
    const trialUrl = new URL(`${prefix}try/`, origin);
    trialUrl.searchParams.set("sample", "python-cli");
    await page.goto(trialUrl.href, { waitUntil: "networkidle" });
    const sampleGoal = await page.locator("[data-testid='trial-goal']").inputValue();
    await page.locator("[data-testid='trial-goal']").fill(userGoal);
    await page.locator("[data-testid='trial-token']").fill(trialCredential);
    await page.locator("[data-testid='trial-executor-model']").fill("synthetic-model");
    await page.locator("[data-testid='trial-planner-model']").fill("synthetic-model");
    await page.locator("[data-testid='check-contract']").click();
    await page.locator("[data-testid='gate-one-card']").waitFor();
    await page.locator("[data-testid='gate-one-confirm']").check();
    await page.locator("[data-testid='launch-session']").click();
    await page.locator("[data-testid='session-progress']").waitFor();
    const gateTwoIdentity = await readTrialRunIdentity(page);
    const zeroTotalHidden =
      (await page.locator("[data-testid='phase-progress']").count()) === 0;

    phaseTotal = 5;
    await page.clock.runFor(1_100);
    await page.locator("[data-testid='phase-progress']").getByText("フェーズ 2 / 5").waitFor();
    const elapsed = page.locator("[data-testid='elapsed-time']");
    const elapsedBefore = Number(await elapsed.getAttribute("data-elapsed-seconds"));
    const elapsedTextBefore = await elapsed.locator("strong").innerText();
    const runningTitle = await page.title();
    await page.clock.runFor(2_200);
    const elapsedAfter = Number(await elapsed.getAttribute("data-elapsed-seconds"));
    const elapsedTextAfter = await elapsed.locator("strong").innerText();
    const phaseText = await page.locator("[data-testid='phase-progress'] strong").innerText();
    const meanText = await page
      .locator("[data-testid='mean-duration-comparison'] strong")
      .innerText();
    const meanLabel = await page
      .locator("[data-testid='mean-duration-comparison'] span")
      .innerText();
    const feedbackAfterMonitor =
      await page.locator("[data-testid='monitor-state'] + [data-testid='execution-feedback']").count();

    const launchedUrl = new URL(page.url());
    const sessionQueryBeforeReload = launchedUrl.searchParams.get("session");
    const sampleConsumedBeforeReload = !launchedUrl.searchParams.has("sample");
    const reloadRequestStart = sessionRequests.length;
    await page.reload({ waitUntil: "networkidle" });
    await page.locator("[data-testid='session-progress']").waitFor();
    const reloadSessionRequests = sessionRequests.slice(reloadRequestStart);
    const reloadOnlyGets =
      reloadSessionRequests.length >= 1 &&
      reloadSessionRequests.every((request) => request.method === "GET");
    const reloadedUrl = new URL(page.url());
    const reloadAutomaticallyReconnected =
      reloadedUrl.searchParams.get("session") === sessionId &&
      !reloadedUrl.searchParams.has("sample");
    const reconnectedIdentity = await readTrialRunIdentity(page);
    const reconnectedElapsed = page.locator("[data-testid='elapsed-time']");
    const elapsedAfterReconnect = Number(
      await reconnectedElapsed.getAttribute("data-elapsed-seconds"),
    );
    const meanAfterReconnect = await page
      .locator("[data-testid='mean-duration-comparison'] strong")
      .innerText();
    const elapsedPreservedAfterReconnect =
      sessionQueryBeforeReload === sessionId && elapsedAfterReconnect >= elapsedAfter;
    const meanPreservedAfterReconnect = meanAfterReconnect === meanText;

    terminalOutcome = "gate4";
    await page.clock.runFor(1_100);
    await page.locator("[data-testid='terminal-gate']").waitFor();
    const terminalIdentity = await readTrialRunIdentity(page);
    const expectedTerminalTitle =
      "✗ 実行結果と次の一手を確認してください | CommandAgent";
    await page.waitForFunction((title) => document.title === title, expectedTerminalTitle);
    const terminalTitle = await page.title();
    const terminalResult = await page.locator("[data-testid='terminal-verdict-summary']").innerText();
    const terminalReason = await page.locator("[data-testid='terminal-assurance-summary']").innerText();
    const terminalNextAction = await page.locator("[data-testid='terminal-status-summary']").innerText();
    const acceptanceFolded = !(await page
      .locator("[data-testid='terminal-acceptance-details']")
      .evaluate((details) => details.open));
    await page.locator("[data-testid='trial-session-files']").waitFor();
    const terminalSectionOrder = await page.evaluate(() => {
      const result = document.querySelector(".verdict-card");
      const action = document.querySelector(".next-action-card");
      const files = document.querySelector("[data-testid='trial-session-files']");
      if (result === null || action === null || files === null) return false;
      return Boolean(result.compareDocumentPosition(action) & Node.DOCUMENT_POSITION_FOLLOWING) &&
        Boolean(action.compareDocumentPosition(files) & Node.DOCUMENT_POSITION_FOLLOWING);
    });
    const completionNotifications = await page.evaluate(
      () => window.__commandagentCompletionNotifications ?? [],
    );
    const notificationMatches =
      completionNotifications.length === 1 &&
      completionNotifications[0].title === "CommandAgent: Gate 4" &&
      completionNotifications[0].body.includes("実行結果と次の一手を確認してください") &&
      completionNotifications[0].body.includes("所要時間");
    const elapsedChanged =
      elapsedAfter >= elapsedBefore + 2 && elapsedTextAfter !== elapsedTextBefore;
    const titleChanged =
      terminalTitle !== runningTitle &&
      terminalTitle === expectedTerminalTitle &&
      !terminalTitle.includes("✔");
    terminalOutcome = "gate3";
    await page.reload({ waitUntil: "networkidle" });
    await page.locator("[data-testid='terminal-gate']").waitFor();
    const gateThreeHeading = await page
      .locator("[data-testid='terminal-result-heading']")
      .innerText();
    const gateThreeVerification = await page
      .locator("[data-testid='terminal-verification-results']")
      .innerText();
    const gateThreeFailureCount = await page
      .locator("[data-testid='terminal-failure-diagnostics']")
      .count();
    const gateThreeBody = await page.locator("body").innerText();
    const gateThreeProjectionOk =
      gateThreeHeading.includes("すべての必須チェックに合格") &&
      gateThreeVerification.includes("検証結果") &&
      gateThreeVerification.includes("browser_readiness") &&
      gateThreeVerification.includes("interaction_evidence") &&
      gateThreeVerification.includes("passed") &&
      gateThreeFailureCount === 0 &&
      !gateThreeBody.includes("FAILED の原因");
    terminalOutcome = "gate4-ready";
    await page.reload({ waitUntil: "networkidle" });
    await page.locator("[data-testid='terminal-gate']").waitFor();
    const gateFourReadyFailureCount = await page
      .locator("[data-testid='terminal-failure-diagnostics']")
      .count();
    const gateFourReadyBody = await page.locator("body").innerText();
    const gateFourReadyProjectionOk =
      gateFourReadyFailureCount === 0 &&
      !gateFourReadyBody.includes("FAILED の原因");
    terminalOutcome = "gate4";
    legacyResponse = true;
    await page.reload({ waitUntil: "networkidle" });
    try {
      await page.locator("[data-testid='terminal-gate']").waitFor();
    } catch (reason) {
      throw new Error(
        `${message(reason)}; page errors=${JSON.stringify(pageErrors)}; body=${await page.locator("body").innerText()}`,
      );
    }
    const legacyGuidance = await page
      .locator("[data-testid='trial-identity-unavailable']")
      .innerText();
    const legacyDiagnostics = await page
      .locator("[data-testid='terminal-failure-diagnostics']")
      .innerText();
    const legacyResponseStayedRendered =
      legacyGuidance.includes("古い gui_server 応答には identity がありません") &&
      !(await page.locator("body").innerText()).includes("This page couldn’t load");
    contractMismatch = true;
    await page.clock.runFor(800);
    const contractWarning = await page
      .locator("[data-testid='gui-contract-warning']")
      .innerText();
    return {
      elapsed_before_seconds: elapsedBefore,
      elapsed_after_seconds: elapsedAfter,
      elapsed_before_text: elapsedTextBefore,
      elapsed_after_text: elapsedTextAfter,
      elapsed_changed: elapsedChanged,
      elapsed_after_reconnect_seconds: elapsedAfterReconnect,
      elapsed_preserved_after_reconnect: elapsedPreservedAfterReconnect,
      sample_goal_before_edit: sampleGoal,
      sample_consumed_before_reload: sampleConsumedBeforeReload,
      reload_automatically_reconnected: reloadAutomaticallyReconnected,
      reload_requests: reloadSessionRequests,
      reload_only_gets: reloadOnlyGets,
      zero_total_hidden: zeroTotalHidden,
      phase_text: phaseText,
      phase_uses_total: phaseText === "フェーズ 2 / 5",
      measured_mean_text: meanText,
      measured_mean_visible: meanText === "平均 10.2 分",
      measured_mean_after_reconnect: meanAfterReconnect,
      mean_preserved_after_reconnect: meanPreservedAfterReconnect,
      mean_is_not_eta: meanLabel.includes("予測ではありません"),
      monitor_and_progress_separate: feedbackAfterMonitor === 1,
      gate_2_identity: gateTwoIdentity,
      reconnected_identity: reconnectedIdentity,
      terminal_identity: terminalIdentity,
      running_title: runningTitle,
      terminal_title: terminalTitle,
      title_changed: titleChanged,
      gate_3_heading: gateThreeHeading,
      gate_3_verification: gateThreeVerification,
      gate_3_failure_count: gateThreeFailureCount,
      gate_3_projection_ok: gateThreeProjectionOk,
      gate_4_ready_failure_count: gateFourReadyFailureCount,
      gate_4_ready_projection_ok: gateFourReadyProjectionOk,
      terminal_result: terminalResult,
      terminal_reason: terminalReason,
      terminal_next_action: terminalNextAction,
      acceptance_folded: acceptanceFolded,
      terminal_section_order: terminalSectionOrder,
      completion_notifications: completionNotifications,
      notification_matches: notificationMatches,
      legacy_identity_guidance: legacyGuidance,
      legacy_identity_stayed_rendered: legacyResponseStayedRendered,
      legacy_failure_diagnostics: legacyDiagnostics,
      contract_mismatch_warning: contractWarning,
      ok:
        elapsedChanged &&
        elapsedPreservedAfterReconnect &&
        sampleGoal === japaneseSampleGoal &&
        sampleConsumedBeforeReload &&
        reloadAutomaticallyReconnected &&
        reloadOnlyGets &&
        meanPreservedAfterReconnect &&
        zeroTotalHidden &&
        phaseText === "フェーズ 2 / 5" &&
        meanText === "平均 10.2 分" &&
        meanLabel.includes("予測ではありません") &&
        feedbackAfterMonitor === 1 &&
        syntheticFeedbackIdentityMatches(gateTwoIdentity) &&
        syntheticFeedbackIdentityMatches(reconnectedIdentity) &&
        syntheticFeedbackIdentityMatches(terminalIdentity) &&
        terminalResult.includes("実行は完了しました") &&
        terminalResult.includes("最終受け入れは合格") &&
        terminalReason.includes("静的な証跡") &&
        terminalReason.includes("独立した CLI 動作プローブは実行されていません") &&
        terminalNextAction.includes("リリースゲートの不合格を修正") &&
        acceptanceFolded &&
        terminalSectionOrder &&
        notificationMatches &&
        legacyResponseStayedRendered &&
        legacyDiagnostics.includes("release_gate_failed") &&
        legacyDiagnostics.includes("browser_route_unavailable") &&
        legacyDiagnostics.includes("browser_readiness") &&
        contractWarning.includes("GUI と gui_server の版が一致していません") &&
        gateThreeProjectionOk &&
        gateFourReadyProjectionOk &&
        titleChanged,
    };
  } finally {
    await page.close();
  }
}

async function probeSessionIndexLease(browser, origin, basePath) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  const sessionId = "0198b9c8-fab8-7000-8000-000000000071";
  const failedSessionId = "0198b9c8-fab8-7000-8000-000000000072";
  let proposalCount = 0;
  let dispatchCount = 0;
  try {
    await page.route("**/api/**", async (route) => {
      const request = route.request();
      const pathname = new URL(request.url()).pathname;
      if (pathname.endsWith("/api/sessions") && request.method() === "GET") {
        await route.fulfill({
          contentType: "application/json",
          status: 200,
          body: JSON.stringify({
            sessions: [
              {
                id: sessionId,
                started_epoch_seconds: 1_723_769_600,
                modified_epoch_seconds: 1_723_769_660,
                gate: "gate_2",
                status: "running",
                profile: "python-cli",
                intent: "create",
                pack: {
                  id: "cli-assist",
                  version: "1.0.0",
                  hash: "sha256:b1dcee70c1a0536954c25639e2d67508d8029328e414aaff030368e7fac844fd",
                  source: "admitted",
                  source_label: "承認済み",
                },
              },
              {
                id: failedSessionId,
                started_epoch_seconds: 1_723_769_500,
                modified_epoch_seconds: 1_723_769_550,
                gate: "gate_4",
                status: "failed",
                profile: "python-cli",
                intent: "fix",
                pack: null,
                failure_diagnostics: {
                  stop_reason: "release_gate_failed",
                  release_gate_reasons: ["browser_route_unavailable"],
                  probe_findings: [
                    {
                      name: "browser_readiness",
                      status: "failed",
                      reasons: ["route returned 500"],
                      evidence_path: ".commandagent/evidence/browser-readiness.json",
                    },
                  ],
                },
              },
            ],
            lease: { status: "running", session_id: sessionId },
          }),
        });
        return;
      }
      if (pathname.endsWith("/api/trial-workspace") && request.method() === "GET") {
        await route.fulfill({
          contentType: "application/json",
          status: 200,
          body: JSON.stringify({ status: "running", session_id: sessionId }),
        });
        return;
      }
      if (pathname.endsWith("/api/session-proposals") && request.method() === "POST") {
        proposalCount += 1;
        await route.fulfill({
          contentType: "application/json",
          status: 200,
          body: JSON.stringify(syntheticProposal()),
        });
        return;
      }
      if (pathname.endsWith("/api/sessions") && request.method() === "POST") {
        dispatchCount += 1;
        await route.fulfill({ status: 500, body: "unexpected dispatch" });
        return;
      }
      await route.continue();
    });

    const prefix = displayBasePath(basePath);
    await page.goto(new URL(`${prefix}try/`, origin).href, { waitUntil: "networkidle" });
    await page.locator("[data-testid='trial-goal']").fill("Synthetic running lease probe");
    await page
      .locator("[data-testid='trial-token']")
      .fill("synthetic-session-index-lease-token-000000000071");
    await page.locator("[data-testid='trial-executor-model']").fill("synthetic-model");
    await page.locator("[data-testid='trial-planner-model']").fill("synthetic-model");
    await page.locator("[data-testid='inspect-workspace-lease']").click();
    await page.locator("[data-testid='lease-inline-notice']").waitFor();
    const leaseText = await page.locator("[data-testid='workspace-lease-status']").innerText();
    const checkContractDisabled = await page
      .locator("[data-testid='check-contract']")
      .isDisabled();
    const leaseInlineNotice = await page
      .locator("[data-testid='lease-inline-notice']")
      .innerText();
    await page.goto(new URL(`${prefix}try/history/`, origin).href, { waitUntil: "networkidle" });
    await page.locator("[data-testid='session-route-link']").first().waitFor();
    const sessionText = await page.locator("[data-testid='trial-session-index']").innerText();
    const inlineDiagnostics = await page
      .locator("[data-testid='session-failure-diagnostics']")
      .count();
    return {
      proposal_count: proposalCount,
      dispatch_count: dispatchCount,
      check_contract_disabled: checkContractDisabled,
      lease_inline_notice: leaseInlineNotice,
      lease_text: leaseText,
      session_text: sessionText,
      inline_diagnostics: inlineDiagnostics,
      ok:
        leaseText.includes("実行中") &&
        leaseText.includes(sessionId) &&
        sessionText.includes(sessionId) &&
        sessionText.includes(failedSessionId) &&
        sessionText.includes("GATE 2（実行） / 実行中") &&
        sessionText.includes("プロファイル: python-cli") &&
        sessionText.includes("目的: 作成") &&
        sessionText.includes("cli-assist@1.0.0 · 承認済み") &&
        !sessionText.includes("release_gate_failed") &&
        !sessionText.includes("browser_route_unavailable") &&
        !sessionText.includes("browser_readiness") &&
        inlineDiagnostics === 0 &&
        checkContractDisabled &&
        leaseInlineNotice.includes(sessionId) &&
        leaseInlineNotice.includes("新しい起動はできません") &&
        proposalCount === 0 &&
        dispatchCount === 0,
    };
  } finally {
    await page.close();
  }
}

async function probeTenMinutePolling(browser, origin, basePath) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  const durationMs = 600_000;
  const fixedIntervalMs = 750;
  const fixedIntervalCalls = 1 + Math.floor(durationMs / fixedIntervalMs);
  const sessionId = "0198b9c8-fab8-7000-8000-000000000080";
  const etag = 'W/"synthetic-unchanged"';
  const observedCalls = [];
  try {
    await page.clock.install({ time: new Date("2026-08-16T00:00:00Z") });
    await page.route("**/api/**", async (route) => {
      const request = route.request();
      const pathname = new URL(request.url()).pathname;
      if (pathname.endsWith("/api/trial-workspace")) {
        await route.fulfill({
          contentType: "application/json",
          status: 200,
          body: JSON.stringify({ status: "idle" }),
        });
        return;
      }
      if (pathname.endsWith("/api/session-proposals")) {
        await route.fulfill({
          contentType: "application/json",
          status: 200,
          body: JSON.stringify(syntheticProposal()),
        });
        return;
      }
      if (pathname.endsWith("/api/sessions") && request.method() === "POST") {
        await route.fulfill({
          contentType: "application/json",
          status: 202,
          body: JSON.stringify({
            id: sessionId,
            started_epoch_seconds: Date.parse("2026-08-16T00:00:00Z") / 1_000,
            gate: "gate_2",
            status: "starting",
            events_path: `.commandagent/runs/${sessionId}/events.jsonl`,
          }),
        });
        return;
      }
      if (pathname.endsWith(`/api/sessions/${sessionId}/paths`) && request.method() === "GET") {
        await route.fulfill({
          contentType: "application/json",
          status: 200,
          body: JSON.stringify({
            id: sessionId,
            working_directory: {
              path: `/private/tmp/commandagent-gui-trial/sessions/${sessionId}`,
              state: "available",
            },
            run_records: {
              directory: `/private/tmp/commandagent-gui-trial/.anvil/runs/${sessionId}`,
              events: `/private/tmp/commandagent-gui-trial/.anvil/runs/${sessionId}/events.jsonl`,
              summary: `/private/tmp/commandagent-gui-trial/.anvil/runs/${sessionId}/summary.md`,
            },
          }),
        });
        return;
      }
      if (pathname.endsWith(`/api/sessions/${sessionId}`) && request.method() === "GET") {
        const ifNoneMatch = request.headers()["if-none-match"] ?? null;
        observedCalls.push({
          sequence: observedCalls.length + 1,
          if_none_match: ifNoneMatch,
        });
        if (ifNoneMatch === etag) {
          await route.fulfill({ status: 304, headers: { etag, "cache-control": "no-cache" } });
          return;
        }
        await route.fulfill({
          contentType: "application/json",
          headers: { etag, "cache-control": "no-cache" },
          status: 200,
          body: JSON.stringify({
            id: sessionId,
            started_epoch_seconds: Date.parse("2026-08-16T00:00:00Z") / 1_000,
            average_duration_seconds: null,
            gate: "gate_2",
            status: "running",
            verdict: null,
            assurance: null,
            phases: [],
            event_count: 0,
            acceptance_sheet: null,
            section5: null,
            events_path: `.commandagent/runs/${sessionId}/events.jsonl`,
            identity: syntheticProposal().identity,
          }),
        });
        return;
      }
      await route.continue();
    });

    const prefix = displayBasePath(basePath);
    await page.goto(new URL(`${prefix}try/`, origin).href, { waitUntil: "networkidle" });
    await page.locator("[data-testid='trial-goal']").fill("Synthetic ten-minute polling probe");
    await page.locator("[data-testid='trial-token']").fill(trialCredential);
    await page.locator("[data-testid='trial-executor-model']").fill("synthetic-model");
    await page.locator("[data-testid='trial-planner-model']").fill("synthetic-model");
    await page.locator("[data-testid='check-contract']").click();
    await page.locator("[data-testid='gate-one-card']").waitFor();
    await page.locator("[data-testid='gate-one-confirm']").check();
    await page.locator("[data-testid='launch-session']").click();
    await page.locator("[data-testid='session-progress']").waitFor();
    await page.waitForFunction(() => document.body.textContent?.includes("実行中"));
    for (let elapsed = 0; elapsed < durationMs; elapsed += 1_000) {
      await page.clock.runFor(1_000);
      await new Promise((resolveTurn) => setImmediate(resolveTurn));
    }

    const conditionalRequests = observedCalls
      .slice(1)
      .every((call) => call.if_none_match === etag);
    const reductionPercent = 100 * (1 - observedCalls.length / fixedIntervalCalls);
    return {
      duration_ms: durationMs,
      fixed_750ms_calls: fixedIntervalCalls,
      observed_call_count: observedCalls.length,
      observed_calls: observedCalls,
      conditional_requests: conditionalRequests,
      reduction_percent: reductionPercent,
      ok:
        observedCalls.length >= 50 &&
        observedCalls.length <= 65 &&
        conditionalRequests &&
        reductionPercent >= 90,
    };
  } finally {
    await page.close();
  }
}

function syntheticFeedbackProposal() {
  const proposal = syntheticProposal();
  return {
    ...proposal,
    card_hash: `sha256:${"6".repeat(64)}`,
    identity: {
      ...proposal.identity,
      request: "Synthetic Gate 2 feedback probe",
      workspace: "<execution-root>",
      contract_ref: "synthetic/feedback",
      contract_checks: ["elapsed and phase feedback"],
      band_measurement: "mocked PolledSession",
      full_meaning: "The feedback probe does not delegate a CLI process.",
      pack: {
        selection: "pinned",
        id: "cli-assist",
        version: "1.0.0",
        hash: `sha256:${"9".repeat(64)}`,
        point: "cli-validation",
        source: "admitted",
      },
    },
    price: {
      ...proposal.price,
      duration_n: 5,
      average_duration_seconds: 612,
    },
  };
}

function syntheticFeedbackSession(sessionId, phaseTotal, outcome, startedEpochSeconds) {
  const terminal = outcome !== "running";
  const gateThree = outcome === "gate3";
  const gateFourReady = outcome === "gate4-ready";
  return {
    id: sessionId,
    started_epoch_seconds: startedEpochSeconds,
    average_duration_seconds: 612,
    gate: gateThree ? "gate_3" : terminal ? "gate_4" : "gate_2",
    status: terminal ? "completed" : "running",
    verdict: gateThree
      ? "full_success"
      : gateFourReady ? "partial" : terminal ? "full_success" : null,
    assurance: gateThree ? "full" : terminal ? "static" : null,
    assurance_reason: gateThree ? null : terminal ? "cli_probe_not_run" : null,
    stop_reason: terminal ? "completed" : null,
    failure_diagnostics: terminal
      ? gateThree
        ? {
            stop_reason: null,
            release_gate_reasons: [],
            probe_findings: [
              {
                name: "browser_readiness",
                status: "passed",
                reasons: [],
                evidence_path: ".commandagent/evidence/browser-readiness.json",
              },
              {
                name: "interaction_evidence",
                status: "passed",
                reasons: [],
                evidence_path: ".commandagent/evidence/interaction.json",
              },
            ],
          }
        : gateFourReady
          ? {
              stop_reason: null,
              release_gate_reasons: [],
              probe_findings: [
                {
                  name: "browser_probe",
                  status: "ready",
                  reasons: [],
                  evidence_path: ".commandagent/evidence/browser-probe-ready.json",
                },
              ],
            }
          : {
              stop_reason: "release_gate_failed",
              release_gate_reasons: ["browser_route_unavailable"],
              probe_findings: [
                {
                  name: "browser_readiness",
                  status: "failed",
                  reasons: ["route returned 500"],
                  evidence_path: ".commandagent/evidence/browser-readiness.json",
                },
              ],
            }
      : { stop_reason: null, release_gate_reasons: [], probe_findings: [] },
    next_action: gateThree || gateFourReady
      ? "none"
      : terminal
        ? "repair_release_gate_failure"
        : null,
    phases: [
      { id: "prepare", index: 1, total: phaseTotal, stage: "complete", status: "completed" },
      {
        id: "implement",
        index: 2,
        total: phaseTotal,
        stage: terminal ? "complete" : "execute",
        status: terminal ? "completed" : "running",
      },
    ],
    event_count: terminal ? 8 : 3,
    acceptance_sheet: terminal
      ? `# Synthetic acceptance\\n\\n${gateThree ? "PASS" : "FAIL"}`
      : null,
    section5: gateThree ? null : terminal ? "FAIL" : null,
    events_path: `.commandagent/runs/${sessionId}/events.jsonl`,
    identity: syntheticFeedbackProposal().identity,
  };
}

async function readTrialRunIdentity(page) {
  const identity = page.locator("[data-testid='trial-run-identity']");
  await identity.waitFor();
  return {
    goal: await identity.locator("[data-testid='trial-run-identity-goal']").innerText(),
    profile: await identity.locator("[data-testid='trial-run-identity-profile']").innerText(),
    intent: await identity.locator("[data-testid='trial-run-identity-intent']").innerText(),
    pack: await identity.locator("[data-testid='trial-run-identity-pack']").innerText(),
    executor_model: await identity
      .locator("[data-testid='trial-run-identity-executor-model']")
      .innerText(),
    planner_model: await identity
      .locator("[data-testid='trial-run-identity-planner-model']")
      .innerText(),
  };
}

function syntheticFeedbackIdentityMatches(identity) {
  return (
    identity.goal === "Synthetic Gate 2 feedback probe" &&
    identity.profile === "python-cli" &&
    identity.intent === "create" &&
    identity.pack === "cli-assist@1.0.0" &&
    identity.executor_model === "ollama / synthetic-model" &&
    identity.planner_model === "ollama / synthetic-model"
  );
}

async function probeTrialRoleLayouts(page) {
  const previousViewport = page.viewportSize();
  try {
    const desktop = await probeTrialRoleLayout(page, { width: 1200, height: 900 }, false);
    const mobile = await probeTrialRoleLayout(page, { width: 390, height: 844 }, true);
    return {
      desktop_1200: desktop,
      mobile_390: mobile,
      ok: desktop.ok && mobile.ok,
    };
  } finally {
    if (previousViewport !== null) await page.setViewportSize(previousViewport);
  }
}

async function probeTrialRoleLayout(page, viewport, compact) {
  const controlIds = [
    "trial-provider",
    "trial-executor-model",
    "trial-planner-provider",
    "trial-planner-model",
  ];
  await page.setViewportSize(viewport);
  await page.locator("[data-testid='trial-planner-role']").waitFor();

  const groupNames = ["Executor / 実行", "Planner / 計画"];
  const labelNames = ["実行プロバイダー", "実行モデル", "計画プロバイダー", "計画モデル"];
  const groupCounts = await Promise.all(
    groupNames.map((name) => page.getByRole("group", { exact: true, name }).count()),
  );

  await page.locator("[data-testid='trial-provider']").focus();
  const tabOrder = [];
  for (const [index] of controlIds.entries()) {
    tabOrder.push(await page.evaluate(() => document.activeElement?.getAttribute("data-testid")));
    if (index < controlIds.length - 1) await page.keyboard.press("Tab");
  }

  const layout = await page.locator(".trial-fields").evaluate((root, expectedControlIds) => {
    const bounds = (element) => {
      const rectangle = element.getBoundingClientRect();
      return {
        bottom: rectangle.bottom,
        left: rectangle.left,
        right: rectangle.right,
        top: rectangle.top,
      };
    };
    const controls = Object.fromEntries(expectedControlIds.map((id) => {
      const control = root.querySelector(`[data-testid='${id}']`);
      const label = control?.closest("label");
      if (control === null || label === null) throw new Error(`Missing Trial role control ${id}`);
      return [id, {
        fieldset: control.closest("fieldset")?.getAttribute("data-testid") ?? null,
        label_count: control.labels?.length ?? 0,
        label_text: control.labels?.[0]?.textContent?.trim() ?? "",
        label_bounds: bounds(label),
      }];
    }));
    const fieldsets = [...root.querySelectorAll(".trial-role-fields")].map((fieldset) => ({
      bounds: bounds(fieldset),
      columns: getComputedStyle(fieldset.querySelector(".trial-role-controls")).gridTemplateColumns,
      legend: fieldset.querySelector(":scope > legend")?.textContent?.trim() ?? "",
      tag_name: fieldset.tagName,
      test_id: fieldset.getAttribute("data-testid"),
    }));
    return {
      controls,
      dom_order: [...root.querySelectorAll(".trial-role-controls input, .trial-role-controls select")]
        .map((control) => control.getAttribute("data-testid")),
      fieldsets,
    };
  }, controlIds);

  const executorProvider = layout.controls["trial-provider"].label_bounds;
  const executorModel = layout.controls["trial-executor-model"].label_bounds;
  const plannerProvider = layout.controls["trial-planner-provider"].label_bounds;
  const plannerModel = layout.controls["trial-planner-model"].label_bounds;
  const executorGroup = layout.fieldsets.find((group) => group.test_id === "trial-executor-role");
  const plannerGroup = layout.fieldsets.find((group) => group.test_id === "trial-planner-role");
  const labelAssociations = controlIds.map((id, index) => ({
    associated: layout.controls[id].label_count === 1 &&
      layout.controls[id].label_text.includes(labelNames[index]),
    control: id,
    expected_label: labelNames[index],
  }));
  const semanticsOk = groupCounts.every((count) => count === 1) &&
    labelAssociations.every((label) => label.associated);
  const groupsOk =
    layout.fieldsets.length === 2 &&
    executorGroup?.tag_name === "FIELDSET" &&
    executorGroup.legend === groupNames[0] &&
    plannerGroup?.tag_name === "FIELDSET" &&
    plannerGroup.legend === groupNames[1] &&
    layout.controls["trial-provider"].fieldset === "trial-executor-role" &&
    layout.controls["trial-executor-model"].fieldset === "trial-executor-role" &&
    layout.controls["trial-planner-provider"].fieldset === "trial-planner-role" &&
    layout.controls["trial-planner-model"].fieldset === "trial-planner-role" &&
    executorGroup.bounds.bottom <= plannerGroup.bounds.top;
  const visualOrderOk = compact
    ? executorProvider.bottom <= executorModel.top && plannerProvider.bottom <= plannerModel.top
    : Math.abs(executorProvider.top - executorModel.top) <= 1 &&
      executorProvider.right <= executorModel.left &&
      Math.abs(plannerProvider.top - plannerModel.top) <= 1 &&
      plannerProvider.right <= plannerModel.left;
  const columnCountOk = layout.fieldsets.every((group) =>
    group.columns.trim().split(/\s+/).length === (compact ? 1 : 2)
  );

  return {
    ...layout,
    accessible_group_counts: groupCounts,
    accessible_label_associations: labelAssociations,
    compact,
    groups_ok: groupsOk,
    semantics_ok: semanticsOk,
    tab_order: tabOrder,
    viewport,
    visual_order_ok: visualOrderOk,
    ok:
      semanticsOk &&
      groupsOk &&
      visualOrderOk &&
      columnCountOk &&
      JSON.stringify(layout.dom_order) === JSON.stringify(controlIds) &&
      JSON.stringify(tabOrder) === JSON.stringify(controlIds),
  };
}

async function trialControlAlignment(page) {
  const [goal, token] = await Promise.all([
    page.locator("[data-testid='trial-goal']").boundingBox(),
    page.locator("[data-testid='trial-token']").boundingBox(),
  ]);
  if (goal === null || token === null) throw new Error("Trial controls are not visible");
  const leftDelta = Math.abs(goal.x - token.x);
  const rightDelta = Math.abs(goal.x + goal.width - (token.x + token.width));
  return {
    aligned: leftDelta <= 1 && rightDelta <= 1,
    goal: { left: goal.x, right: goal.x + goal.width },
    left_delta_px: leftDelta,
    right_delta_px: rightDelta,
    token: { left: token.x, right: token.x + token.width },
    viewport_width: page.viewportSize()?.width ?? 0,
  };
}

async function probeGateOneHashLayout(page, expectedViewportWidth) {
  const elements = await page
    .locator("[data-testid='gate-one-card-markdown'], .confirmation-id .hash-line")
    .evaluateAll((targets) =>
      targets.map((target) => {
        const hashes = target.textContent?.match(/sha256:[0-9a-f]+/g) ?? [];
        return {
          class_name: target.getAttribute("class") ?? "",
          client_width: target.clientWidth,
          hash_count: hashes.length,
          scroll_width: target.scrollWidth,
          scroll_width_within_client: target.scrollWidth <= target.clientWidth,
          test_id: target.getAttribute("data-testid"),
        };
      }),
    );
  const viewportWidth = page.viewportSize()?.width ?? 0;
  return {
    elements,
    expected_viewport_width: expectedViewportWidth,
    ok:
      viewportWidth === expectedViewportWidth &&
      elements.length === 2 &&
      elements.every(
        (element) =>
          element.client_width > 0 &&
          element.hash_count > 0 &&
          element.scroll_width_within_client,
      ),
    viewport_width: viewportWidth,
  };
}

async function probeGateOneRecovery(page, expected) {
  await page.locator("[data-testid='gate-one-edit']").click();
  await page.locator("[data-testid='trial-active-stage'][data-stage='compose']").waitFor();
  const editValues = await readTrialComposeValues(page);
  const edit = {
    proposal_discarded: (await page.locator("[data-testid='gate-one-card']").count()) === 0,
    values: reportTrialComposeValues(editValues),
    values_preserved: trialComposeValuesMatch(editValues, expected, true),
  };

  await page.locator("[data-testid='check-contract']").click();
  await page.locator("[data-testid='gate-one-card']").waitFor();
  await page.locator("[data-testid='gate-one-confirm']").check();
  const reproposalResponsePromise = page.waitForResponse((response) => {
    const url = new URL(response.url());
    return response.request().method() === "POST" && url.pathname.endsWith("/api/session-proposals");
  });
  await page.locator("[data-testid='gate-one-repropose']").click();
  const reproposalResponse = await reproposalResponsePromise;
  await page.locator("[data-testid='gate-one-card']").waitFor();
  const repropose = {
    confirmation_reset: !(await page.locator("[data-testid='gate-one-confirm']").isChecked()),
    proposal_replaced: reproposalResponse.ok(),
    response_status: reproposalResponse.status(),
  };

  const failureCases = [
    {
      code: "trial_confirmation_stale",
      guidance: "やり直し",
      status: 412,
    },
    {
      code: "trial_confirmation_required",
      guidance: "Gate 1",
      status: 428,
    },
    {
      code: "trial_token_invalid",
      guidance: "トークン",
      status: 401,
    },
  ];
  const recoveries = [];
  for (const [index, failure] of failureCases.entries()) {
    const routePattern = "**/api/sessions";
    const rejectLaunch = async (route) => {
      const requestUrl = new URL(route.request().url());
      if (
        route.request().method() !== "POST" ||
        !requestUrl.pathname.endsWith("/api/sessions")
      ) {
        await route.continue();
        return;
      }
      await route.fulfill({
        body: JSON.stringify({
          code: failure.code,
          error: `synthetic ${failure.code}`,
        }),
        contentType: "application/json",
        status: failure.status,
      });
    };
    await page.route(routePattern, rejectLaunch);
    try {
      await page.locator("[data-testid='gate-one-confirm']").check();
      await page.locator("[data-testid='launch-session']").click();
      await page.locator("[data-testid='trial-active-stage'][data-stage='compose']").waitFor();
      const error = page.locator(".trial-compose > .trial-error[role='alert']");
      await error.waitFor();
      if (failure.status === 401) {
        await page.waitForFunction(
          () => document.querySelector("[data-testid='trial-token']")?.value === "",
        );
      }
      const values = await readTrialComposeValues(page);
      recoveries.push({
        error: await error.innerText(),
        guidance_visible: (await error.innerText()).includes(failure.guidance),
        inputs_preserved: trialComposeValuesMatch(values, expected, failure.status !== 401),
        proposal_discarded: (await page.locator("[data-testid='gate-one-card']").count()) === 0,
        status: failure.status,
        token_cleared: failure.status !== 401 || values.token === "",
        values: reportTrialComposeValues(values),
      });
    } finally {
      await page.unroute(routePattern, rejectLaunch);
    }
    if (index < failureCases.length - 1) {
      await page.locator("[data-testid='check-contract']").click();
      await page.locator("[data-testid='gate-one-card']").waitFor();
    }
  }

  return {
    edit,
    recoveries,
    repropose,
    ok:
      edit.proposal_discarded &&
      edit.values_preserved &&
      repropose.confirmation_reset &&
      repropose.proposal_replaced &&
      recoveries.length === failureCases.length &&
      recoveries.every(
        (recovery) =>
          recovery.guidance_visible &&
          recovery.inputs_preserved &&
          recovery.proposal_discarded &&
          recovery.token_cleared,
      ),
  };
}

async function readTrialComposeValues(page) {
  return {
    goal: await page.locator("[data-testid='trial-goal']").inputValue(),
    model: await page.locator("[data-testid='trial-executor-model']").inputValue(),
    pack: await page.locator("[data-testid='trial-pack']").inputValue(),
    plannerModel: await page.locator("[data-testid='trial-planner-model']").inputValue(),
    plannerProvider: await page.locator("[data-testid='trial-planner-provider']").inputValue(),
    profile: await page.locator("[data-testid='trial-profile']").inputValue(),
    provider: await page.locator("[data-testid='trial-provider']").inputValue(),
    token: await page.locator("[data-testid='trial-token']").inputValue(),
    workingDirectory: await page.locator("[data-testid='trial-working-directory']").inputValue(),
  };
}

function trialComposeValuesMatch(actual, expected, requireToken) {
  return (
    actual.goal === expected.goal &&
    actual.model === expected.model &&
    actual.pack === expected.pack &&
    actual.plannerModel === expected.plannerModel &&
    actual.plannerProvider === expected.plannerProvider &&
    actual.profile === expected.profile &&
    actual.provider === expected.provider &&
    (!requireToken || actual.token === expected.token) &&
    actual.workingDirectory === expected.workingDirectory
  );
}

function reportTrialComposeValues({ token, ...values }) {
  return { ...values, token_state: token === "" ? "cleared" : "present" };
}

async function mobileStageScroll(page, selector) {
  await page.waitForFunction((targetSelector) => {
    const target = document.querySelector(targetSelector);
    const topbar = document.querySelector(".topbar");
    const heading = target?.querySelector("h2");
    if (target === null || topbar === null || heading === null) return false;
    const headingBounds = heading.getBoundingClientRect();
    const topbarBottom = topbar.getBoundingClientRect().bottom;
    const scrollMarginTop = Number.parseFloat(getComputedStyle(target).scrollMarginTop);
    return (
      scrollMarginTop > topbar.getBoundingClientRect().height &&
      headingBounds.top >= topbarBottom - 1 &&
      headingBounds.bottom <= window.innerHeight
    );
  }, selector);
  return page.locator(selector).evaluate((target) => {
    const topbar = document.querySelector(".topbar");
    const heading = target.querySelector("h2");
    if (topbar === null || heading === null) {
      throw new Error("Stage heading or sticky top bar is missing");
    }
    const targetTop = target.getBoundingClientRect().top;
    const headingBounds = heading.getBoundingClientRect();
    const topbarBottom = topbar.getBoundingClientRect().bottom;
    return {
      clearance_px: headingBounds.top - topbarBottom,
      clearsStickyHeader:
        headingBounds.top >= topbarBottom - 1 && headingBounds.bottom <= window.innerHeight,
      heading_bottom_px: headingBounds.bottom,
      heading_top_px: headingBounds.top,
      scroll_margin_top_px: Number.parseFloat(getComputedStyle(target).scrollMarginTop),
      target_top_px: targetTop,
      topbar_bottom_px: topbarBottom,
    };
  });
}

async function runtimeHeaderLayout(page) {
  return page.locator(".topbar").evaluate((topbar) => {
    const brand = topbar.querySelector(".brand");
    const summary = topbar.querySelector(".runtime-summary");
    const badges = [...topbar.querySelectorAll(".runtime-badge")];
    if (brand === null || summary === null || badges.length !== 2) {
      throw new Error("Runtime header elements are missing");
    }
    const bounds = topbar.getBoundingClientRect();
    const brandBounds = brand.getBoundingClientRect();
    const summaryBounds = summary.getBoundingClientRect();
    const badgeLayouts = badges.map((badge) => {
      const badgeBounds = badge.getBoundingClientRect();
      const textNode = [...badge.childNodes].find(
        (node) => node.nodeType === Node.TEXT_NODE && node.textContent?.trim(),
      );
      if (textNode === undefined) throw new Error("Runtime badge text is missing");
      const range = document.createRange();
      range.selectNodeContents(textNode);
      return {
        height_px: badgeBounds.height,
        line_count: range.getClientRects().length,
        text: textNode.textContent?.trim() ?? "",
      };
    });
    const fitsViewport = bounds.left >= 0 && bounds.right <= window.innerWidth;
    const itemsSeparated = brandBounds.right <= summaryBounds.left;
    const badgesStayOnOneLine = badgeLayouts.every((badge) => badge.line_count === 1);
    return {
      badges: badgeLayouts,
      brand_summary_gap_px: summaryBounds.left - brandBounds.right,
      fits_viewport: fitsViewport,
      ok:
        window.innerWidth === 390 &&
        bounds.height <= 61 &&
        fitsViewport &&
        itemsSeparated &&
        badgesStayOnOneLine,
      topbar_height_px: bounds.height,
      viewport_width: window.innerWidth,
    };
  });
}

async function singleLineTextLayout(locator) {
  return locator.evaluate((element) => {
    const textNode = [...element.childNodes].find(
      (node) => node.nodeType === Node.TEXT_NODE && node.textContent?.trim(),
    );
    if (textNode === undefined) throw new Error("Visible control text is missing");
    const range = document.createRange();
    range.selectNodeContents(textNode);
    const bounds = element.getBoundingClientRect();
    const lineCount = range.getClientRects().length;
    return {
      fits_viewport: bounds.left >= 0 && bounds.right <= window.innerWidth,
      line_count: lineCount,
      single_line: lineCount === 1,
      text: textNode.textContent?.trim() ?? "",
      white_space: getComputedStyle(element).whiteSpace,
    };
  });
}

async function allEnabled(locator, expectedCount) {
  return locator.evaluateAll(
    (controls, count) =>
      controls.length === count && controls.every((control) => control.disabled === false),
    expectedCount,
  );
}

async function probeOverviewRuntimeStates(browser, origin, basePath) {
  const prefix = displayBasePath(basePath);
  const expectedPrefix = basePath === "/" ? "/" : `${basePath}/`;
  const sessionId = "overview-active-smoke-session";
  const runtimeResponse = {
    gui_contract_version: guiContract.contract_version,
    trial_available: true,
    trial_token_auth_enabled: true,
    prerequisites: {
      execution_root: { status: "ready", detail: "synthetic execution root ready" },
      extension_root: { status: "ready", detail: "synthetic extension root ready" },
      commandagent_binary: { status: "ready", detail: "synthetic commandagent ready" },
      trial_authentication: { status: "action_required", detail: "synthetic token required" },
    },
    session: { id: sessionId, state: "running" },
  };

  const activePage = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  const failedPage = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  try {
    await activePage.route("**/api/runtime-status", (route) => route.fulfill({
      body: JSON.stringify(runtimeResponse),
      contentType: "application/json",
      status: 200,
    }));
    await activePage.goto(new URL(prefix, origin).href, { waitUntil: "networkidle" });
    const activeCta = activePage.locator("[data-testid='overview-active-session-cta']");
    await activeCta.waitFor();
    const active = {
      cta_href: await activeCta.getAttribute("href"),
      cta_text: await activeCta.innerText(),
      runtime_state: await activePage
        .locator("[data-testid='overview-live-status']")
        .getAttribute("data-runtime-state"),
      status_text: await activePage.locator("[data-testid='overview-live-status']").innerText(),
    };

    await failedPage.route("**/api/runtime-status", (route) => route.fulfill({
      body: JSON.stringify({ code: "runtime_unavailable", error: "synthetic runtime failure" }),
      contentType: "application/json",
      status: 503,
    }));
    await failedPage.goto(new URL(prefix, origin).href, { waitUntil: "domcontentloaded" });
    await failedPage
      .locator("[data-testid='overview-live-status'][data-runtime-state='unavailable']")
      .waitFor();
    const failed = {
      active_cta_count: await failedPage.locator("[data-testid='overview-active-session-cta']").count(),
      first_use_text: await failedPage.locator("[data-testid='getting-started-prerequisites']").innerText(),
      runtime_state: await failedPage
        .locator("[data-testid='overview-live-status']")
        .getAttribute("data-runtime-state"),
      status_text: await failedPage.locator("[data-testid='overview-live-status']").innerText(),
    };

    return {
      active,
      failed,
      ok:
        active.cta_href === `${expectedPrefix}try/status/?session=${sessionId}` &&
        active.cta_text === "実行中セッションを見る" &&
        active.runtime_state === "ready" &&
        active.status_text.includes("実行中") &&
        active.status_text.includes(sessionId.slice(0, 12)) &&
        failed.active_cta_count === 0 &&
        failed.runtime_state === "unavailable" &&
        failed.status_text.includes("状態取得失敗") &&
        failed.status_text.includes("利用可能とは判断しません") &&
        failed.first_use_text.includes("以前の値を準備済みとして扱いません"),
    };
  } finally {
    await activePage.close();
    await failedPage.close();
  }
}

async function probeMobile(browser, origin, basePath) {
  const page = await browser.newPage({
    isMobile: true,
    viewport: { width: 390, height: 844 },
  });
  try {
    const prefix = displayBasePath(basePath);
    const dashboard = await page.goto(new URL(prefix, origin).href, { waitUntil: "networkidle" });
    const dashboardHeading = await page.locator("h1").innerText();
    const dashboardIntroOneLine = await page.locator(".page-intro > p").isHidden();
    const hero = page.locator("[data-testid='overview-hero']");
    await hero.waitFor();
    const heroColumns = await hero.evaluate((element) => getComputedStyle(element).gridTemplateColumns);
    const trialCta = page.locator("[data-testid='overview-trial-cta']");
    const trialCtaTarget = await trialCta.evaluate((element) => {
      const bounds = element.getBoundingClientRect();
      return { height: bounds.height, width: bounds.width };
    });
    const workflowCount = await page.locator("[data-testid='overview-flow'] > li").count();
    const layerCount = await page.locator("[data-testid='overview-extension-layers'] > li").count();
    const firstUseRouteCount = await page.locator(".getting-started-route-grid a").count();
    const reloadResponse = await page.reload({ waitUntil: "networkidle" });
    await hero.waitFor();
    const directReloadKeepsHero =
      reloadResponse?.status() === 200 &&
      (await page.locator("[data-testid='overview-trial-cta']").isVisible());
    await page.screenshot({
      fullPage: true,
      path: join(outputDirectory, `${basePath === "/" ? "root" : "proxy-commandagent"}-overview-mobile.png`),
    });
    const dashboardFits = await page.evaluate(
      () => document.documentElement.scrollWidth <= window.innerWidth,
    );
    const assets = await page.goto(new URL(`${prefix}assets/`, origin).href, {
      waitUntil: "networkidle",
    });
    const assetsHeading = await page.locator("h1").innerText();
    await page.waitForFunction(
      () => document.querySelector("[data-testid='extension-root-status']")?.getAttribute("data-status") === "ready",
    );
    const assetsFits = await page.evaluate(
      () => document.documentElement.scrollWidth <= window.innerWidth,
    );
    const mobileLayerCount = await page.locator("[data-testid='extension-layer-card']").count();
    const mobileProfileCount = await page.locator("[data-testid='extension-profile-row']").count();
    await page.screenshot({
      fullPage: true,
      path: join(outputDirectory, `${basePath === "/" ? "root" : "proxy-commandagent"}-extensions-mobile.png`),
    });
    const trial = await page.goto(new URL(`${prefix}try/`, origin).href, {
      waitUntil: "networkidle",
    });
    const trialHeading = await page.locator("h1").innerText();
    const trialIntroOneLine = await page.locator(".page-intro > p").isHidden();
    await page.locator("[data-testid='reconnect-card']").waitFor();
    const trialFits = await page.evaluate(
      () => document.documentElement.scrollWidth <= window.innerWidth,
    );
    return {
      dashboard: {
        direct_reload_keeps_hero: directReloadKeepsHero,
        fits_viewport: dashboardFits,
        first_use_route_count: firstUseRouteCount,
        heading: dashboardHeading,
        hero_columns: heroColumns,
        intro_one_line: dashboardIntroOneLine,
        layer_count: layerCount,
        status: dashboard?.status() ?? 0,
        trial_cta_target: trialCtaTarget,
        workflow_count: workflowCount,
      },
      extensions: {
        fits_viewport: assetsFits,
        heading: assetsHeading,
        layer_count: mobileLayerCount,
        profile_count: mobileProfileCount,
        status: assets?.status() ?? 0,
      },
      trial: { fits_viewport: trialFits, heading: trialHeading, intro_one_line: trialIntroOneLine, status: trial?.status() ?? 0 },
      ok:
        dashboard?.status() === 200 &&
        dashboardHeading === "概要" &&
        dashboardIntroOneLine &&
        dashboardFits &&
        directReloadKeepsHero &&
        !heroColumns.includes(" ") &&
        trialCtaTarget.height >= 44 &&
        trialCtaTarget.width >= 44 &&
        workflowCount === 5 &&
        layerCount === 4 &&
        firstUseRouteCount === 4 &&
        assets?.status() === 200 &&
        assetsHeading === "拡張" &&
        assetsFits &&
        mobileLayerCount === 4 &&
        mobileProfileCount >= 1 &&
        trial?.status() === 200 &&
        trialHeading === "トライアル実行指示" &&
        trialIntroOneLine &&
        trialFits,
    };
  } finally {
    await page.close();
  }
}

function syntheticProposal() {
  return {
    confirmation_required: true,
    card_hash: `sha256:${"8".repeat(64)}`,
    card_markdown: "# Synthetic Gate 1 polling probe",
    identity: {
      request: "Synthetic ten-minute polling probe",
      workspace: "<execution-root>",
      profile: "python-cli",
      intent: "create",
      task_family: "cli",
      route_bases: ["smoke=synthetic"],
      contract_ref: "synthetic/polling",
      contract_checks: ["conditional status polling"],
      band_full: 1,
      band_denominator: 1,
      band_rate: "1/1",
      band_arm: "smoke",
      band_measurement: "virtual clock",
      band_source: "gui/scripts/smoke.mjs",
      full_meaning: "The exported page keeps one representation and revalidates it.",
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
      source: "synthetic",
    },
  };
}

async function installPollFailure(page, mode) {
  await page.evaluate((failureMode) => {
    const nativeFetch = window.fetch.bind(window);
    window.__commandagentTrialPollInjection = { count: 0, mode: failureMode };
    window.fetch = async (input, init) => {
      const request = input instanceof Request ? input : null;
      const method = (init?.method ?? request?.method ?? "GET").toUpperCase();
      const rawUrl = typeof input === "string" ? input : request?.url ?? String(input);
      const path = new URL(rawUrl, window.location.href).pathname;
      const injection = window.__commandagentTrialPollInjection;
      if (
        injection !== undefined &&
        injection.count === 0 &&
        method === "GET" &&
        /\/api\/sessions\/[0-9a-f-]{36}$/.test(path)
      ) {
        injection.count += 1;
        if (failureMode === "network") {
          throw new TypeError("Synthetic browser fetch rejection");
        }
        const response = new Response(null, { status: 200 });
        return new Proxy(response, {
          get(target, property) {
            if (property === "type") return "opaqueredirect";
            const value = Reflect.get(target, property, target);
            return typeof value === "function" ? value.bind(target) : value;
          },
        });
      }
      return nativeFetch(input, init);
    };
  }, mode);
}

async function installSessionConflict(page, sessionId) {
  await page.evaluate((activeSessionId) => {
    const nativeFetch = window.fetch.bind(window);
    window.__commandagentTrialConflictInjection = { count: 0 };
    window.fetch = async (input, init) => {
      const request = input instanceof Request ? input : null;
      const method = (init?.method ?? request?.method ?? "GET").toUpperCase();
      const rawUrl = typeof input === "string" ? input : request?.url ?? String(input);
      const path = new URL(rawUrl, window.location.href).pathname;
      if (method === "POST" && /\/api\/sessions$/.test(path)) {
        window.__commandagentTrialConflictInjection.count += 1;
        return new Response(
          JSON.stringify({
            code: "trial_workspace_running",
            error: `trial workspace is already running session ${activeSessionId}`,
          }),
          { headers: { "content-type": "application/json" }, status: 409 },
        );
      }
      return nativeFetch(input, init);
    };
  }, sessionId);
}

async function probeTrialLayout(page, expectedStage, primarySelector, expectedVisibleStateIds) {
  const previousViewport = page.viewportSize();
  await page.setViewportSize({ width: 390, height: 844 });
  await page.locator("[data-testid='trial-active-stage']").waitFor();
  await page.waitForTimeout(450);

  const stage = await page.locator("[data-testid='trial-active-stage']").getAttribute("data-stage");
  const stepLabels = await page.locator("[data-testid='trial-stage-nav'] strong").allInnerTexts();
  const primary = page.locator(primarySelector).first();
  await primary.waitFor();
  const primaryBox = await primary.boundingBox();
  const bottomNavigationBox = await page.locator(".sidebar").boundingBox();
  const primaryInInitialViewport =
    primaryBox !== null &&
    primaryBox.y >= 0 &&
    primaryBox.y + primaryBox.height <= 844 &&
    (bottomNavigationBox === null || primaryBox.y + primaryBox.height <= bottomNavigationBox.y);
  const visibleStateIds = await page
    .locator(
      "[data-testid='gate-one-card'], [data-testid='session-progress'], [data-testid='terminal-gate']",
    )
    .evaluateAll((elements) =>
      elements
        .filter((element) => {
          const style = window.getComputedStyle(element);
          return style.display !== "none" && style.visibility !== "hidden" && element.getClientRects().length > 0;
        })
        .map((element) => element.getAttribute("data-testid")),
    );

  if (previousViewport !== null) await page.setViewportSize(previousViewport);
  const expectedLabels = ["依頼", "確認", "実行", "結果"];
  const oneStateVisible =
    visibleStateIds.length === expectedVisibleStateIds.length &&
    expectedVisibleStateIds.every((id) => visibleStateIds.includes(id));
  return {
    stage,
    step_labels: stepLabels,
    visible_state_ids: visibleStateIds,
    primary_in_initial_viewport: primaryInInitialViewport,
    one_state_visible: oneStateVisible,
    ok:
      stage === expectedStage &&
      stepLabels.join("\u0000") === expectedLabels.join("\u0000") &&
      primaryInInitialViewport &&
      oneStateVisible,
  };
}

async function probePage(page, origin, basePath, relativePath, expectedHeading, expectedTitle) {
  const prefix = displayBasePath(basePath);
  const url = new URL(`${prefix}${relativePath}`, origin).href;
  const response = await page.goto(url, { waitUntil: "networkidle" });
  const heading = await page.locator("h1").innerText();
  const title = await page.title();
  return {
    status: response?.status() ?? 0,
    heading,
    headingMatches: heading === expectedHeading,
    title,
    titleMatches: title === expectedTitle,
  };
}

async function probeShellNavigation(browser, origin, basePath) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  const prefix = displayBasePath(basePath);
  const routes = [
    { id: "dashboard", href: prefix, heading: "概要", label: "概要" },
    { id: "try", href: `${prefix}try/`, heading: "トライアル実行指示", label: "トライアル" },
    { id: "assets", href: `${prefix}assets/`, heading: "拡張", label: "拡張" },
    {
      id: "run",
      href: `${prefix}runs/?id=`,
      heading: "リポジトリ実行記録",
      label: "リポジトリ実行記録",
    },
    {
      id: "measurements",
      href: `${prefix}measurements/`,
      heading: "計測",
      label: "計測",
    },
  ];

  try {
    await page.goto(new URL(prefix, origin).href, { waitUntil: "networkidle" });
    const marker = `shell-navigation-${Date.now()}`;
    await page.evaluate((value) => {
      window.__commandagentShellNavigationMarker = value;
    }, marker);

    const observations = [await observeActiveShellRoute(page, routes[0], origin, marker)];
    for (const route of [...routes.slice(1), routes[0]]) {
      const link = page.locator(".sidebar .nav-link").filter({ hasText: route.label });
      const renderedHref = await link.getAttribute("href");
      await link.click();
      const expected = new URL(route.href, origin);
      await page.waitForFunction(
        ({ heading, pathname, search }) =>
          window.location.pathname === pathname &&
          window.location.search === search &&
          document.querySelector("h1")?.textContent?.trim() === heading,
        { heading: route.heading, pathname: expected.pathname, search: expected.search },
      );
      observations.push({
        ...(await observeActiveShellRoute(page, route, origin, marker)),
        rendered_href_before_navigation: renderedHref,
      });
    }

    const clientNavigationPreservedDocument = observations.every(
      (observation) => observation.document_marker_preserved,
    );
    const ariaCurrentPage = observations.every(
      (observation) => observation.aria_current_page,
    );
    const linksMatchBasePath = observations.every(
      (observation) => observation.href_matches_base_path,
    );
    return {
      routes: observations,
      client_navigation_preserved_document: clientNavigationPreservedDocument,
      aria_current_page: ariaCurrentPage,
      links_match_base_path: linksMatchBasePath,
      ok: clientNavigationPreservedDocument && ariaCurrentPage && linksMatchBasePath,
    };
  } finally {
    await page.close();
  }
}

async function observeActiveShellRoute(page, route, origin, marker) {
  const activeLinks = page.locator(".sidebar .nav-link[aria-current='page']");
  const activeCount = await activeLinks.count();
  const activeText = activeCount === 1 ? await activeLinks.innerText() : "";
  const activeHref = activeCount === 1 ? await activeLinks.getAttribute("href") : null;
  const expectedHref = new URL(route.href, origin);
  const renderedHref = activeHref === null ? null : new URL(activeHref, origin);
  return {
    route: route.id,
    active_text: activeText,
    active_href: activeHref,
    expected_href: `${expectedHref.pathname}${expectedHref.search}`,
    aria_current_page: activeCount === 1 && activeText.includes(route.label),
    href_matches_base_path:
      renderedHref !== null &&
      renderedHref.pathname === expectedHref.pathname &&
      renderedHref.search === expectedHref.search,
    document_marker_preserved: await page.evaluate(
      (value) => window.__commandagentShellNavigationMarker === value,
      marker,
    ),
  };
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

async function probePackWizard(page, browser, origin, basePath) {
  const prefix = displayBasePath(basePath);
  const assetsUrl = new URL(`${prefix}assets/`, origin).href;
  let catalogRequests = 0;
  page.on("request", (request) => {
    if (new URL(request.url()).pathname === `${prefix}api/packs`) catalogRequests += 1;
  });
  await page.goto(assetsUrl, { waitUntil: "networkidle" });
  const assetsAccessibility = await probeAssetsAccessibility(page);
  const authOff = await probePackWizardAuthOff(browser, origin, basePath);
  await page.evaluate(
    ({ key, token }) => window.sessionStorage.setItem(key, token),
    { key: trialTokenStorageKey(basePath), token: trialCredential },
  );
  await page.reload({ waitUntil: "networkidle" });
  await page.locator("#asset-tab-packs").click();
  await page.locator("[data-testid='pack-wizard-open']").click();
  await page.locator("[data-testid='pack-wizard-target']").waitFor();
  await page.waitForFunction(
    () => !document.querySelector("[data-testid='pack-wizard-profile']")?.hasAttribute("disabled"),
  );
  const expectedProfiles = await page.evaluate(async (url) => {
    const response = await fetch(url);
    if (!response.ok) throw new Error(`trial options returned ${response.status}`);
    const options = await response.json();
    return options.profiles.map((option) => option.id);
  }, new URL(`${prefix}api/trial-options`, origin).href);
  const wizardProfiles = await page
    .locator("[data-testid='pack-wizard-profile'] option")
    .evaluateAll((options) => options.map((option) => option.value));
  const profilesMatchTrial = JSON.stringify(wizardProfiles) === JSON.stringify(expectedProfiles);
  await page.getByRole("button", { name: "出発点を選ぶ" }).click();
  await page.locator("[data-testid='pack-wizard-nextjs-acme']").check();
  await page.getByRole("button", { name: "編集を開始" }).click();

  const assist = page.locator("[data-testid='pack-wizard-assist']");
  const validAssist = await assist.inputValue();
  await assist.fill(`${validAssist}unexpected: true\n`);
  await page.getByRole("button", { name: "保存して検証" }).click();
  const issueList = page.locator("[data-testid='pack-wizard-issues']");
  await issueList.waitFor();
  const issueText = await issueList.innerText();
  const focusAction = issueList.getByRole("button", { name: "該当項目へ移動" }).first();
  const focusTarget = await focusAction.getAttribute("data-focus-target");
  await focusAction.click();
  await page.waitForFunction(() => document.activeElement?.id === "pack-wizard-assist");
  const activeAfterFailure = await page.evaluate(() => document.activeElement?.id ?? null);

  await assist.fill(validAssist);
  await page.getByRole("button", { name: "保存して検証" }).click();
  const success = page.locator("[data-testid='pack-verification-success']");
  await success.waitFor();
  const verifiedHash = await page.locator("[data-testid='pack-wizard-hash']").innerText();

  await page.getByRole("button", { name: "編集に戻る" }).click();
  const editedAssist = `${validAssist}# unsaved Issue 165 edit\n`;
  await assist.fill(editedAssist);
  await page.locator(".pack-wizard-steps li:nth-child(4) button").click();
  await page.getByRole("button", { name: "保存済みの内容を再検証" }).click();
  await success.waitFor();
  const reverifiedHash = await page.locator("[data-testid='pack-wizard-hash']").innerText();
  await page.getByRole("button", { name: "編集に戻る" }).click();
  const displayedMembers = await readWizardMembers(page);
  const displayedBytesReconciled =
    displayedMembers["assist.yaml"] === validAssist &&
    displayedMembers["assist.yaml"] !== editedAssist;
  await page.locator(".pack-wizard-steps li:nth-child(4) button").click();
  await page.locator("[data-testid='pack-wizard-to-pin']").click();
  const catalogRequestsBeforePin = catalogRequests;
  await page.locator("[data-testid='pack-wizard-pin-action']").click();
  await page.locator("[data-testid='pack-wizard-pinned']").waitFor();
  const pinnedCatalogRow = page
    .locator("[data-testid='extension-pack-row']")
    .filter({ hasText: "nextjs-acme@1.0.0" });
  await pinnedCatalogRow.waitFor();
  const catalogRefreshedAfterPin =
    catalogRequests > catalogRequestsBeforePin &&
    (await pinnedCatalogRow.locator(".pack-source").innerText()) ===
      "ローカル（未承認・帯域未計測）";
  const pinnedDetail = await page.evaluate(
    async ({ packUrl, token }) => {
      const response = await fetch(packUrl, {
        headers: { "x-commandagent-trial-authorization": `Bearer ${token}` },
      });
      if (!response.ok) throw new Error(`pinned pack detail returned ${response.status}`);
      return response.json();
    },
    {
      packUrl: new URL(
        `${prefix}api/extensions/packs/nextjs-acme/1.0.0`,
        origin,
      ).href,
      token: trialCredential,
    },
  );
  const pinnedBytesMatchDisplay = memberMapsEqual(pinnedDetail.files, displayedMembers);
  const trialLink = page.locator("[data-testid='pack-wizard-trial-link']");
  const trialHref = await trialLink.getAttribute("href");
  if (trialHref === null) throw new Error("pinned wizard has no Trial handoff");
  const selector = new URL(trialHref, page.url()).searchParams.get("pack");

  await page.locator(".pack-wizard-steps li:nth-child(1) button").click();
  const pinnedTargetDisabled =
    (await page.locator("[data-testid='pack-wizard-profile']").isDisabled()) &&
    (await page.locator("[data-testid='pack-wizard-intent']").isDisabled());
  await page.locator(".pack-wizard-steps li:nth-child(2) button").click();
  const pinnedStartingPointDisabled = await page
    .locator("input[name='pack-starting-point']")
    .first()
    .isDisabled();
  await page.locator(".pack-wizard-steps li:nth-child(3) button").click();
  const pinnedEditorDisabled =
    pinnedTargetDisabled &&
    pinnedStartingPointDisabled &&
    (await page.locator("[data-testid='pack-wizard-id']").isDisabled()) &&
    (await page.locator("[data-testid='pack-wizard-version']").isDisabled()) &&
    (await page.locator("[data-testid='pack-wizard-assist']").isDisabled()) &&
    (await page.locator("[data-testid='pack-wizard-eval']").isDisabled()) &&
    (await page.locator("[data-testid='pack-wizard-material'] textarea").first().isDisabled());
  await page.locator(".pack-wizard-steps li:nth-child(5) button").click();

  const trialPage = await browser.newPage({ viewport: { width: 1200, height: 900 } });
  let selectedPack = null;
  try {
    const trialResponse = await trialPage.goto(new URL(trialHref, page.url()).href, {
      waitUntil: "networkidle",
    });
    await trialPage.locator("[data-testid='trial-pack']").waitFor();
    selectedPack = await trialPage.locator("[data-testid='trial-pack']").inputValue();
    if (trialResponse?.status() !== 200) {
      throw new Error(`wizard Trial handoff returned ${trialResponse?.status()}`);
    }
  } finally {
    await trialPage.close();
  }

  await page.locator("[data-testid='pack-wizard-new-version']").click();
  await page.locator("[data-testid='pack-wizard-editor']").waitFor();
  const pinnedNextVersion = await page.locator("[data-testid='pack-wizard-version']").inputValue();
  const pinnedNextDraftEditable =
    !(await page.locator("[data-testid='pack-wizard-id']").isDisabled()) &&
    !(await page.locator("[data-testid='pack-wizard-version']").isDisabled()) &&
    !(await page.locator("[data-testid='pack-wizard-assist']").isDisabled());
  const pinnedNextMembers = await readWizardMembers(page);
  const pinnedNextMembersCopied = memberMapsMatchNextVersion(
    displayedMembers,
    pinnedNextMembers,
    "1.0.0",
    pinnedNextVersion,
  );
  await page.getByRole("button", { name: "保存して検証" }).click();
  await success.waitFor();
  const stagedNextDetail = await page.evaluate(
    async ({ packUrl, token }) => {
      const response = await fetch(packUrl, {
        headers: { "x-commandagent-trial-authorization": `Bearer ${token}` },
      });
      if (!response.ok) throw new Error(`next pack detail returned ${response.status}`);
      return response.json();
    },
    {
      packUrl: new URL(
        `${prefix}api/extensions/packs/nextjs-acme/${pinnedNextVersion}`,
        origin,
      ).href,
      token: trialCredential,
    },
  );
  const pinnedNextVersionStaged =
    (await page.locator("[data-testid='pack-wizard']").getAttribute("data-lifecycle")) === "staged" &&
    stagedNextDetail.version === pinnedNextVersion &&
    stagedNextDetail.report.status === "staged";
  await page.locator("[data-testid='pack-wizard-to-pin']").click();
  await page.locator("[data-testid='pack-wizard-pin-action']").click();
  await page.locator("[data-testid='pack-wizard-pinned']").waitFor();
  await page.locator(".pack-retire-panel summary").click();
  await page.locator("[data-testid='pack-wizard-retire-confirm']").check();
  await page.locator("[data-testid='pack-wizard-retire-action']").click();
  await page.locator("[data-testid='pack-wizard-retired']").waitFor();
  const retiredHasNoTrialLink = (await page.locator("[data-testid='pack-wizard-trial-link']").count()) === 0;
  await page.locator(".pack-wizard-steps li:nth-child(3) button").click();
  const retiredEditorDisabled = await page.locator("[data-testid='pack-wizard-assist']").isDisabled();
  await page.locator(".pack-wizard-steps li:nth-child(5) button").click();
  await page.locator("[data-testid='pack-wizard-new-version']").click();
  await page.locator("[data-testid='pack-wizard-editor']").waitFor();
  const retiredNextVersion = await page.locator("[data-testid='pack-wizard-version']").inputValue();
  const retiredNextDraftEditable =
    retiredNextVersion === "1.0.2" &&
    !(await page.locator("[data-testid='pack-wizard-assist']").isDisabled()) &&
    (await page.locator("[data-testid='pack-wizard']").getAttribute("data-lifecycle")) === "draft";
  const retiredNextMembersCopied = memberMapsMatchNextVersion(
    pinnedNextMembers,
    await readWizardMembers(page),
    pinnedNextVersion,
    retiredNextVersion,
  );
  const profileWizard = await probeProfileWizard(page, origin, basePath);

  return {
    active_after_failure: activeAfterFailure,
    assets_accessibility: assetsAccessibility,
    auth_off: authOff,
    catalog_refreshed_after_pin: catalogRefreshedAfterPin,
    displayed_bytes_reconciled: displayedBytesReconciled,
    failure_focus_target: focusTarget,
    failure_text: issueText,
    pinned_bytes_match_display: pinnedBytesMatchDisplay,
    pinned_editor_disabled: pinnedEditorDisabled,
    pinned_next_draft_editable: pinnedNextDraftEditable,
    pinned_next_members_copied: pinnedNextMembersCopied,
    pinned_next_version: pinnedNextVersion,
    pinned_next_version_staged: pinnedNextVersionStaged,
    profile_wizard: profileWizard,
    retired_editor_disabled: retiredEditorDisabled,
    retired_has_no_trial_link: retiredHasNoTrialLink,
    retired_next_draft_editable: retiredNextDraftEditable,
    retired_next_members_copied: retiredNextMembersCopied,
    retired_next_version: retiredNextVersion,
    selected_pack: selectedPack,
    selector,
    trial_profiles: expectedProfiles,
    wizard_profiles: wizardProfiles,
    wizard_profiles_match_trial: profilesMatchTrial,
    reverified_hash: reverifiedHash,
    verified_hash: verifiedHash,
    ok:
      assetsAccessibility.ok &&
      authOff.ok &&
      catalogRefreshedAfterPin &&
      profilesMatchTrial &&
      issueText.includes("assist.yaml") &&
      focusTarget === "pack-wizard-assist" &&
      activeAfterFailure === "pack-wizard-assist" &&
      verifiedHash === expectedNextjsAcmeHash &&
      reverifiedHash === verifiedHash &&
      displayedBytesReconciled &&
      pinnedBytesMatchDisplay &&
      pinnedDetail.report.hash === reverifiedHash &&
      pinnedEditorDisabled &&
      pinnedNextVersion === "1.0.1" &&
      pinnedNextDraftEditable &&
      pinnedNextMembersCopied &&
      pinnedNextVersionStaged &&
      profileWizard.ok &&
      selector === "nextjs-acme@1.0.0" &&
      selectedPack === selector &&
      retiredEditorDisabled &&
      retiredHasNoTrialLink &&
      retiredNextDraftEditable &&
      retiredNextMembersCopied,
  };
}

async function probeProfileWizard(page, origin, basePath) {
  const prefix = displayBasePath(basePath);
  await page.locator("#asset-tab-profiles").click();
  const launcher = page.locator("[data-testid='profile-wizard-open']");
  await launcher.waitFor();
  const launcherEnabled = !(await launcher.isDisabled());
  await launcher.click();
  await page.locator("[data-testid='profile-wizard']").waitFor();
  const token = page.locator("[data-testid='profile-wizard-token']");
  if ((await token.count()) === 1) await token.fill(trialCredential);
  await page.locator("[data-testid='profile-wizard-preview']").click();
  const confirmation = page.locator("[data-testid='profile-wizard-confirmation']");
  await confirmation.waitFor();
  const confirmationText = await confirmation.innerText();
  const hash = await confirmation.locator("code").nth(2).innerText();
  await page.locator("[data-testid='profile-wizard-confirm']").check();
  await page.locator("[data-testid='profile-wizard-register']").click();
  const result = page.locator("[data-testid='profile-registration-result']");
  await result.waitFor();
  const restartRequired = await result.getAttribute("data-restart-required");
  const resultText = await result.innerText();
  const row = page
    .locator("[data-testid='profile-supply-row']")
    .filter({ hasText: "neutral-profile" });
  await row.waitFor();
  const rowText = await row.innerText();
  const trialOptions = await page.evaluate(async (url) => {
    const response = await fetch(url);
    if (!response.ok) throw new Error(`trial options returned ${response.status}`);
    return response.json();
  }, new URL(`${prefix}api/trial-options`, origin).href);
  const unavailableBeforeRestart = trialOptions.profiles.every(
    (profile) => profile.id !== "neutral-profile",
  );
  await page.locator("[data-testid='profile-wizard-register']").click();
  await page.waitForFunction(
    () => document.querySelector("[data-testid='profile-registration-result'] strong")?.textContent?.includes("同一内容"),
  );
  const idempotentText = await result.innerText();
  return {
    confirmation_text: confirmationText,
    exact_hash: hash,
    idempotent_text: idempotentText,
    launcher_enabled: launcherEnabled,
    restart_required: restartRequired,
    result_text: resultText,
    row_text: rowText,
    unavailable_before_restart: unavailableBeforeRestart,
    ok:
      launcherEnabled &&
      hash.startsWith("sha256:") &&
      confirmationText.includes("neutral-profile") &&
      confirmationText.includes("profiles/neutral-profile/manifest.toml") &&
      confirmationText.includes("draft / 未承認") &&
      confirmationText.includes("上限 static") &&
      restartRequired === "true" &&
      resultText.includes("保存成功と runtime 反映は別") &&
      rowText.includes("runtime 未反映") &&
      rowText.includes(hash) &&
      unavailableBeforeRestart &&
      idempotentText.includes("同一内容"),
  };
}

async function probeAssetsAccessibility(page) {
  const tabs = page.locator("[role='tab']");
  await tabs.first().waitFor();
  const tabSemantics = await tabs.evaluateAll((elements) =>
    elements.map((element) => ({
      controls: element.getAttribute("aria-controls"),
      selected: element.getAttribute("aria-selected"),
      tabIndex: element.getAttribute("tabindex"),
    })),
  );

  const profilesTab = page.locator("#asset-tab-profiles");
  await profilesTab.focus();
  await profilesTab.press("ArrowRight");
  const packsSelected = await selectedAssetTab(page);
  await page.locator("#asset-tab-packs").press("End");
  const disclosure = page.locator("#asset-panel-references .document-card > button").first();
  await disclosure.waitFor();
  const disclosureCollapsed = await disclosure.getAttribute("aria-expanded");
  const disclosureControls = await disclosure.getAttribute("aria-controls");
  const disclosureGlyphHidden =
    (await disclosure.locator("i").getAttribute("aria-hidden")) === "true";
  await disclosure.click();
  const disclosureExpanded = await disclosure.getAttribute("aria-expanded");
  const disclosureTargetExists =
    disclosureControls !== null && (await page.locator(`#${disclosureControls}`).count()) === 1;

  await page.addScriptTag({ content: axeSource });
  const axe = [];
  axe.push(await assetAxeResult(page, "references"));

  await page.locator("#asset-tab-references").press("End");
  const endSelected = await selectedAssetTab(page);
  axe.push(await assetAxeResult(page, "references"));

  await page.locator("#asset-tab-references").press("Home");
  const homeSelected = await selectedAssetTab(page);
  await page.locator("#asset-tab-profiles").press("ArrowLeft");
  await page.locator("#asset-tab-references").press("ArrowLeft");
  const leftWrapped = await selectedAssetTab(page);
  await page.locator("#asset-tab-packs").press("ArrowRight");
  const rightWrapped = await selectedAssetTab(page);
  await page.locator("#asset-tab-references").press("Home");
  await page.locator("#asset-tab-profiles").press("ArrowRight");
  axe.push(await assetAxeResult(page, "packs"));

  const presence = await page
    .locator("[data-testid='extension-pack-row'] footer > span")
    .allInnerTexts();
  const presenceUsesText =
    presence.length > 0 &&
    presence.every((value) => /^(✓|−)\s+(assist|eval)\.yaml: (あり|なし)$/.test(value.trim()));

  return {
    axe,
    disclosure: {
      collapsed: disclosureCollapsed,
      controls: disclosureControls,
      expanded: disclosureExpanded,
      glyph_hidden: disclosureGlyphHidden,
      target_exists: disclosureTargetExists,
    },
    keyboard: {
      packs_selected: packsSelected,
      end_selected: endSelected,
      home_selected: homeSelected,
      left_wrapped: leftWrapped,
      right_wrapped: rightWrapped,
    },
    presence,
    tab_semantics: tabSemantics,
    ok:
      tabSemantics.length === 3 &&
      tabSemantics.every(
        (item, index) =>
          item.controls !== null &&
          item.selected === (index === 0 ? "true" : "false") &&
          item.tabIndex === (index === 0 ? "0" : "-1"),
      ) &&
      packsSelected === "packs" &&
      endSelected === "references" &&
      homeSelected === "profiles" &&
      leftWrapped === "packs" &&
      rightWrapped === "references" &&
      disclosureCollapsed === "false" &&
      disclosureExpanded === "true" &&
      disclosureGlyphHidden &&
      disclosureTargetExists &&
      presenceUsesText &&
      axe.every((result) => result.violation_count === 0),
  };
}

async function selectedAssetTab(page) {
  return page.locator("[role='tab'][aria-selected='true']").evaluate((tab) =>
    tab.id.replace("asset-tab-", ""),
  );
}

async function assetAxeResult(page, tab) {
  return page.evaluate(async (activeTab) => {
    const result = await window.axe.run(document, {
      runOnly: {
        type: "rule",
        values: [
          "aria-allowed-attr",
          "aria-allowed-role",
          "aria-required-attr",
          "aria-required-children",
          "aria-required-parent",
          "aria-valid-attr",
          "aria-valid-attr-value",
          "button-name",
          "scrollable-region-focusable",
        ],
      },
    });
    return {
      tab: activeTab,
      violation_count: result.violations.length,
      violations: result.violations.map((violation) => ({
        id: violation.id,
        targets: violation.nodes.flatMap((node) => node.target),
      })),
    };
  }, tab);
}

async function probePackWizardAuthOff(browser, origin, basePath) {
  const prefix = displayBasePath(basePath);
  const page = await browser.newPage({ viewport: { width: 1200, height: 900 } });
  await page.route("**/api/runtime-status", (route) =>
    route.fulfill({
      body: JSON.stringify({
        prerequisites: {
          commandagent_binary: { detail: "ready", status: "ready" },
          execution_root: { detail: "ready", status: "ready" },
          extension_root: { detail: "ready", status: "ready" },
          trial_authentication: { detail: "disabled", status: "ready" },
        },
        session: null,
        gui_contract_version: guiContract.contract_version,
        trial_available: true,
        trial_token_auth_enabled: false,
      }),
      contentType: "application/json",
      status: 200,
    }),
  );
  await page.route("**/api/packs", async (route) => {
    const response = await route.fetch();
    const packs = await response.json();
    if (packs.length > 0) packs[0] = { ...packs[0], warning: "synthetic catalog warning" };
    await route.fulfill({ response, json: packs });
  });

  try {
    const assetsUrl = new URL(`${prefix}assets/`, origin).href;
    await page.goto(assetsUrl, { waitUntil: "networkidle" });
    await page.evaluate(
      ({ key }) => window.sessionStorage.setItem(key, "token-that-must-be-cleared"),
      { key: trialTokenStorageKey(basePath) },
    );
    await page.reload({ waitUntil: "networkidle" });

    await page.locator("#asset-tab-packs").click();
    const warningStatus = page.locator("[data-testid='pack-warning-status']");
    await warningStatus.waitFor();
    const warningStatusText = await warningStatus.innerText();
    const warningCards = page.locator("#asset-panel-packs .pack-card.warning");
    const warningNotes = await warningCards
      .locator("[data-testid='pack-warning'][role='note']")
      .count();
    const warningAlerts = await warningCards
      .locator("[data-testid='pack-warning'][role='alert']")
      .count();

    await page.locator("[data-testid='pack-wizard-open']").click();
    await page.locator("[data-testid='pack-wizard-target']").waitFor();
    await page.getByRole("button", { name: "出発点を選ぶ" }).click();
    await page.getByRole("button", { name: "編集を開始" }).click();
    const authDisabledNote = page.locator("[data-testid='pack-wizard-token-auth-disabled']");
    await authDisabledNote.waitFor();
    const tokenInputCount = await page.locator("[data-testid='pack-wizard-token']").count();
    const storedToken = await page.evaluate(
      ({ key }) => window.sessionStorage.getItem(key),
      { key: trialTokenStorageKey(basePath) },
    );

    return {
      disabled_note: await authDisabledNote.innerText(),
      stored_token: storedToken,
      token_input_count: tokenInputCount,
      warning_alerts: warningAlerts,
      warning_notes: warningNotes,
      warning_status: warningStatusText,
      ok:
        tokenInputCount === 0 &&
        storedToken === null &&
        warningNotes === 1 &&
        warningAlerts === 0 &&
        warningStatusText === "1 件のパック警告があります。",
    };
  } finally {
    await page.close();
  }
}

async function readWizardMembers(page) {
  const members = {};
  const assist = await page.locator("[data-testid='pack-wizard-assist']").inputValue();
  const evalDocument = await page.locator("[data-testid='pack-wizard-eval']").inputValue();
  if (assist.trim() !== "") members["assist.yaml"] = assist;
  if (evalDocument.trim() !== "") members["eval.yaml"] = evalDocument;
  const materials = await page.locator("[data-testid='pack-wizard-material']").evaluateAll((rows) =>
    rows.map((row) => ({
      content: row.querySelector("textarea")?.value ?? "",
      name: row.querySelector("input")?.value ?? "",
    })),
  );
  for (const material of materials) members[`materials/${material.name}`] = material.content;
  return members;
}

function memberMapsEqual(left, right) {
  const entries = (members) => Object.entries(members).sort(([a], [b]) => a.localeCompare(b));
  return JSON.stringify(entries(left)) === JSON.stringify(entries(right));
}

function memberMapsMatchNextVersion(previous, next, previousVersion, nextVersion) {
  const replaceVersion = (document) =>
    document.replace(`  version: ${previousVersion}`, `  version: ${nextVersion}`);
  const expected = {
    ...previous,
    ...(previous["assist.yaml"] === undefined
      ? {}
      : { "assist.yaml": replaceVersion(previous["assist.yaml"]) }),
    ...(previous["eval.yaml"] === undefined
      ? {}
      : { "eval.yaml": replaceVersion(previous["eval.yaml"]) }),
  };
  return memberMapsEqual(expected, next);
}

async function probeExtensionCatalog(page) {
  const layerCards = page.locator("[data-testid='extension-layer-card']");
  await layerCards.first().waitFor();
  const layerLabels = await layerCards.evaluateAll((cards) =>
    cards.map((card) => card.getAttribute("data-layer")),
  );
  const layerMetadataComplete = await layerCards.evaluateAll((cards) =>
    cards.every((card) => {
      const labels = [...card.querySelectorAll(".extension-metadata dt")].map((term) =>
        term.textContent?.trim(),
      );
      return ["layer", "source", "status", "hash", "assurance", "登録／昇格"].every((label) =>
        labels.includes(label),
      );
    }),
  );
  await page.waitForFunction(
    () => document.querySelector("[data-testid='extension-root-status']")?.getAttribute("data-status") === "ready",
  );
  const extensionRootStatus = await page
    .locator("[data-testid='extension-root-status']")
    .getAttribute("data-status");
  const profileRows = page.locator("[data-testid='extension-profile-row']");
  await profileRows.first().waitFor();
  const profileCount = await profileRows.count();
  const profileMetadata = await profileRows.first().locator(".extension-metadata dt").allInnerTexts();
  const profileIssueHref = await profileRows
    .first()
    .locator("[data-testid='profile-registration-issue-link']")
    .getAttribute("href");
  const profileHasExactHash = (await profileRows.first().locator(".extension-metadata code").innerText())
    .startsWith("sha256:");
  const profileWizardLauncherEnabled = !(await page
    .locator("[data-testid='profile-wizard-open']")
    .isDisabled());
  const suppliedRows = page.locator("[data-testid='profile-supply-row']");
  await suppliedRows.first().waitFor();
  const suppliedProfileText = await suppliedRows.first().innerText();
  const suppliedProfilePath = await suppliedRows.first().locator("code").first().innerText();

  await page.locator("#asset-tab-references").click();
  const referencesAreNotExtensions = (await page.locator("#asset-panel-references h2").innerText()) ===
    "Contract / Suite は拡張種別ではありません";
  await page.locator("#asset-tab-packs").click();
  const rows = page.locator("[data-testid='extension-pack-row']");
  await rows.first().waitFor();
  const rowCount = await rows.count();
  const sourceLabels = await rows.locator(".pack-source").allInnerTexts();
  const trialLink = rows.locator("[data-testid='pack-trial-link']").first();
  const trialLinkText = await trialLink.innerText();
  const href = await trialLink.getAttribute("href");
  if (href === null) throw new Error("extension catalog has no eligible Trial handoff");
  const selector = new URL(href, page.url()).searchParams.get("pack");
  const response = await page.goto(new URL(href, page.url()).href, { waitUntil: "networkidle" });
  const selectedPack = await page.locator("[data-testid='trial-pack']").inputValue();
  return {
    row_count: rowCount,
    extension_root_status: extensionRootStatus,
    layer_labels: layerLabels,
    layer_metadata_complete: layerMetadataComplete,
    profile_count: profileCount,
    profile_has_exact_hash: profileHasExactHash,
    profile_issue_href: profileIssueHref,
    profile_metadata: profileMetadata,
    profile_wizard_launcher_enabled: profileWizardLauncherEnabled,
    supplied_profile_path: suppliedProfilePath,
    supplied_profile_text: suppliedProfileText,
    references_are_not_extensions: referencesAreNotExtensions,
    selected_pack: selectedPack,
    selector,
    source_labels: sourceLabels,
    status: response?.status() ?? 0,
    ok:
      response?.status() === 200 &&
      JSON.stringify(layerLabels) === JSON.stringify(["Layer 1", "Layer 2", "Layer 3", "Layer 4"]) &&
      layerMetadataComplete &&
      extensionRootStatus === "ready" &&
      profileHasExactHash &&
      profileWizardLauncherEnabled &&
      suppliedProfilePath.startsWith("profiles/") &&
      !suppliedProfilePath.startsWith("/") &&
      suppliedProfileText.includes("Trial 利用可") &&
      suppliedProfileText.includes("draft / 未承認 / 保証上限 static") &&
      profileIssueHref?.startsWith("https://github.com/Kewton/CommandAgent/issues/new?") &&
      ["layer", "source", "status", "hash", "assurance", "登録／昇格"].every((label) =>
        profileMetadata.includes(label),
      ) &&
      referencesAreNotExtensions &&
      sourceLabels.includes("承認済み") &&
      sourceLabels.includes("リポジトリ（未承認）") &&
      trialLinkText.includes("トライアルで使う") &&
      selector !== null &&
      selectedPack === selector,
  };
}

async function startServer(
  basePath,
  executionRoot,
  delegateBin = commandagentBin,
  extraArguments = [],
  extraEnvironment = {},
) {
  const extensionRoot = `${executionRoot}-extensions`;
  await mkdir(extensionRoot, { recursive: true, mode: 0o700 });
  await chmod(extensionRoot, 0o700);
  await cp(
    join(
      repositoryRoot,
      "tests/corpus/apps/issue117-draft-profile/extension-root/profiles/static-site",
    ),
    join(extensionRoot, "profiles/static-site"),
    { recursive: true },
  );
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
      "--runs-root",
      runsRoot,
      "--bench-root",
      benchRoot,
      "--execution-root",
      executionRoot,
      "--extension-root",
      extensionRoot,
      "--trial-token-auth",
      "on",
      "--commandagent-bin",
      delegateBin,
      ...extraArguments,
    ],
    {
      cwd: repositoryRoot,
      env: {
        ...process.env,
        GUI_TRIAL_TOKEN: trialCredential,
        ...extraEnvironment,
      },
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

async function readEventually(path) {
  const deadline = Date.now() + 10_000;
  while (Date.now() < deadline) {
    try {
      return await readFile(path, "utf8");
    } catch (reason) {
      if (reason?.code !== "ENOENT") throw reason;
    }
    await new Promise((resolveDelay) => setTimeout(resolveDelay, 50));
  }
  throw new Error(`timed out waiting for ${path}`);
}

function cliArgumentValue(arguments_, name) {
  const index = arguments_.indexOf(name);
  return index === -1 ? null : arguments_[index + 1] ?? null;
}

function displayBasePath(basePath) {
  return basePath === "/" ? "/" : `${basePath}/`;
}

function trialTokenStorageKey(basePath) {
  return `commandagent.gui.trial-token:${basePath}`;
}

function deferred() {
  let resolvePromise;
  const promise = new Promise((resolve) => {
    resolvePromise = resolve;
  });
  return { promise, resolve: resolvePromise };
}

function valueArgument(arguments_, name) {
  const index = arguments_.indexOf(name);
  if (index === -1 || arguments_[index + 1] === undefined) return null;
  return resolveIfPath(name, arguments_[index + 1]);
}

function resolveIfPath(name, value) {
  return ["--output", "--commandagent-bin", "--fixture"].includes(name) ? resolve(value) : value;
}

function message(reason) {
  return reason instanceof Error ? reason.stack ?? reason.message : String(reason);
}

function countOccurrences(haystack, needle) {
  return haystack.split(needle).length - 1;
}
