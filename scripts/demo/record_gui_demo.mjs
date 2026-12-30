// Record a real GUI Trial walkthrough against a running gui_server.
// Produces: <out>/frames/*.png + *.txt (visible page text), <out>/gui-demo.gif,
// <out>/metadata.json, and named tutorial screenshots under <out>/shots/.
// Nothing is mocked: the delegated commandagent run is real and the GIF shows
// whatever the run produced. When the run did not end, no GIF is written and
// the script exits non-zero.
import { createRequire } from "node:module";
import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { homedir, platform, release, arch } from "node:os";
import { spawnSync } from "node:child_process";

const args = Object.fromEntries(
  process.argv.slice(2).map((arg) => {
    const [key, ...rest] = arg.replace(/^--/, "").split("=");
    return [key, rest.join("=") || "true"];
  }),
);
if (!args.attempt || !/^[1-9][0-9]*$/.test(args.attempt)) {
  console.error("--attempt is required and must be a positive integer");
  process.exit(2);
}
const ATTEMPT = Number(args.attempt);
const BASE = args.base ?? "http://127.0.0.1:4173";
const OUT = resolve(args.out ?? "gui-demo");
if (existsSync(OUT)) {
  let entries = null;
  try {
    entries = readdirSync(OUT);
  } catch {
    entries = null;
  }
  if (entries === null || entries.length > 0) {
    console.error("--out exists and is not empty; refusing to reuse a folder (use one folder per attempt)");
    process.exit(2);
  }
}
const MODEL = args.model ?? "qwen3.8:27b-mlx";
const TIMEOUT_MS = Number(args["timeout-ms"] ?? 1_800_000);
const FFMPEG = args.ffmpeg ?? "ffmpeg";
const METADATA = args.metadata ? resolve(args.metadata) : join(OUT, "metadata.json");
const OLLAMA_HOST = args["ollama-host"] ?? "http://127.0.0.1:9";
const LM_STUDIO_HOST = args["lm-studio-host"] ?? "http://127.0.0.1:9";
const BASE_URL = args["base-url"] ?? "http://127.0.0.1:9";

const require = createRequire(import.meta.url);
const playwrightPath =
  process.env.COMMANDAGENT_PLAYWRIGHT_PATH ??
  join(homedir(), ".anvil", "tools", "interaction-probe", "node_modules", "playwright");
let playwright;
try {
  playwright = require(playwrightPath);
} catch (error) {
  console.error(
    `Playwright is not installed at ${playwrightPath}; not installing it (${error.code ?? error.name}).`,
  );
  process.exit(1);
}
const { chromium } = playwright;
mkdirSync(join(OUT, "frames"), { recursive: true });
mkdirSync(join(OUT, "shots"), { recursive: true });

const frames = [];
const visibleTexts = [];
const pacingChanges = [];
let frameIndex = 0;
const log = (...items) => console.log(new Date().toISOString(), ...items);

async function withTopbarAtTop(page, action) {
  const previous = await page.evaluate(() => {
    const bar = document.querySelector(".topbar");
    const scroll = { x: window.scrollX, y: window.scrollY };
    if (bar !== null) {
      bar.dataset.recordingStyle = bar.getAttribute("style") ?? "";
      bar.style.position = "static";
    }
    window.scrollTo(0, 0);
    return { held: bar !== null, scroll };
  });
  try {
    await action();
  } finally {
    await page.evaluate(({ held, scroll }) => {
      if (held) {
        const bar = document.querySelector(".topbar");
        if (bar !== null) {
          const previous = bar.dataset.recordingStyle ?? "";
          delete bar.dataset.recordingStyle;
          if (previous) bar.setAttribute("style", previous);
          else bar.removeAttribute("style");
        }
      }
      window.scrollTo(scroll.x, scroll.y);
    }, previous);
  }
}

async function bringTopIntoView(page, selector, extra = 12) {
  await page.evaluate(
    ({ selector, extra }) => {
      const target = document.querySelector(selector);
      if (target === null) return;
      const topbar = document.querySelector(".topbar");
      const topbarHeight = topbar === null ? 0 : topbar.getBoundingClientRect().height;
      const top = window.scrollY + target.getBoundingClientRect().top - topbarHeight - extra;
      window.scrollTo(0, Math.max(0, top));
    },
    { selector, extra },
  );
  await page.waitForTimeout(300);
}

async function scrollToProgress(page) {
  const visible = await page
    .locator(".phase-list")
    .first()
    .isVisible()
    .catch(() => false);
  if (visible) await bringTopIntoView(page, ".phase-list", 16);
}

const NETWORK_IDLE_TIMEOUT_MS = 5_000;

async function waitForNavigationSettle(page) {
  await page.waitForLoadState("domcontentloaded").catch(() => null);
  await page
    .waitForLoadState("networkidle", { timeout: NETWORK_IDLE_TIMEOUT_MS })
    .catch(() => null);
  await page.waitForTimeout(500);
}

async function waitForLaunchPage(page) {
  await page
    .waitForURL(
      (url) =>
        url.pathname.includes("/try/status/") ||
        url.pathname.includes("/try/history/detail/"),
      { timeout: 60_000 },
    )
    .catch(() => null);
  await waitForNavigationSettle(page);
  await page.waitForTimeout(1_000);
  for (let attempt = 0; attempt < 3; attempt += 1) {
    try {
      await page.waitForFunction(
        () => {
          const text = document.body?.innerText ?? "";
          if (text.includes("session パラメーター未指定")) return false;
          if (location.pathname.includes("/try/history/detail/")) {
            return (
              document.querySelector('[data-testid="trial-working-directory-path"]') !== null ||
              document.querySelector('[data-testid="terminal-result-heading"]') !== null
            );
          }
          return (
            document.querySelector(".phase-row") !== null ||
            document.querySelector('[data-testid="terminal-result-heading"]') !== null
          );
        },
        { timeout: 30_000 },
      );
      return;
    } catch {
      await waitForNavigationSettle(page);
      await page.waitForTimeout(400);
    }
  }
}

async function readVisibleText(page) {
  return page.evaluate(() => {
    const parts = [document.body.innerText];
    const isVisible = (element) => {
      const style = window.getComputedStyle(element);
      if (style.display === "none" || style.visibility === "hidden") return false;
      return element.getClientRects().length > 0;
    };
    for (const element of document.querySelectorAll("input, textarea, select")) {
      if (!isVisible(element)) continue;
      if (element.tagName === "INPUT") {
        if (element.type === "password") continue;
        if (element.value) parts.push(element.value);
      } else if (element.tagName === "TEXTAREA") {
        if (element.value) parts.push(element.value);
      } else if (element.tagName === "SELECT") {
        const option = element.options[element.selectedIndex];
        if (option) {
          const label = (option.textContent ?? "").trim();
          if (label) parts.push(label);
          if (option.value) parts.push(option.value);
        }
      }
    }
    return parts.join("\n");
  });
}

async function readMonitorState(page) {
  for (let attempt = 0; ; attempt += 1) {
    try {
      return await page.evaluate(() => ({
        phases: [...document.querySelectorAll(".phase-row")].map((row) => row.innerText.replace(/\s+/g, " ")).join(" | "),
        terminal: document.querySelector('[data-testid="terminal-result-heading"]') !== null,
        elapsed: document.body.innerText.match(/経過時間\s*\n?\s*(\d\d:\d\d:\d\d)/)?.[1] ?? "",
      }));
    } catch (error) {
      if (attempt >= 3 || !String(error).includes("context was destroyed")) throw error;
      await page.waitForTimeout(400);
      await waitForNavigationSettle(page);
    }
  }
}

async function frame(page, holdSeconds, shotName) {
  const path = join(OUT, "frames", `f${String(frameIndex++).padStart(4, "0")}.png`);
  const textPath = path.replace(/\.png$/, ".txt");
  let visibleText = "";
  let captured = false;
  let lastBefore = "";
  let lastAfter = "";
  for (let attempt = 0; attempt < 6; attempt += 1) {
    try {
      const before = await readVisibleText(page);
      await page.screenshot({ path, fullPage: false });
      const after = await readVisibleText(page);
      lastBefore = before;
      lastAfter = after;
      if (before === after) {
        visibleText = after;
        captured = true;
        break;
      }
      await page.waitForTimeout(300);
    } catch (error) {
      if (!String(error).includes("context was destroyed")) throw error;
      if (attempt === 5) throw error;
      await page.waitForTimeout(400);
      await waitForNavigationSettle(page);
    }
  }
  if (captured) {
    writeFileSync(textPath, visibleText, "utf8");
    visibleTexts.push(visibleText);
  } else {
    log("frame text did not settle:", path, "saving before and after text");
    const beforeAndAfter = `${lastBefore}\n\n--- after frame ---\n\n${lastAfter}\n`;
    writeFileSync(textPath, beforeAndAfter, "utf8");
    visibleTexts.push(beforeAndAfter);
  }
  const picture = readFileSync(path);
  const previousPicture =
    frames.length > 0 ? readFileSync(frames[frames.length - 1].path) : null;
  if (previousPicture === null || !picture.equals(previousPicture)) {
    frames.push({ path, textPath, duration: holdSeconds });
    pacingChanges.push({
      by: "record_gui_demo.mjs",
      kind: "frame_hold",
      frame: frames.length - 1,
      seconds: holdSeconds,
    });
  }
  if (shotName) {
    const shotPath = join(OUT, "shots", `${shotName}.png`);
    for (let attempt = 0; ; attempt += 1) {
      try {
        await withTopbarAtTop(page, () =>
          page.screenshot({ path: shotPath, fullPage: true }),
        );
        break;
      } catch (error) {
        if (attempt >= 3 || !String(error).includes("context was destroyed")) throw error;
        await page.waitForTimeout(400);
        await waitForNavigationSettle(page);
      }
    }
  }
}

function apiUrl(path) {
  const base = BASE.endsWith("/") ? BASE : `${BASE}/`;
  return new URL(path.replace(/^\//, ""), base).toString();
}

async function fetchJson(path) {
  const response = await fetch(apiUrl(path));
  if (!response.ok) throw new Error(`GET ${path} returned ${response.status}`);
  return response.json();
}

function lineValue(text, label) {
  const lines = text.replace(/\r\n?/g, "\n").split("\n");
  for (const line of lines) {
    const position = line.indexOf(label);
    if (position !== -1) return line.slice(position + label.length).trim();
  }
  return null;
}

function findShownScope() {
  for (const text of visibleTexts) {
    for (const label of ["変更可能な範囲:", "Writable scope:"]) {
      const value = lineValue(text, label);
      if (value) return value;
    }
  }
  return null;
}

function readSummary(eventsPath, summaryPath) {
  let buildCommit = null;
  try {
    const summary = readFileSync(summaryPath, "utf8");
    const match = summary.match(/^Build:\s+(\S+)/m);
    if (match) buildCommit = match[1];
  } catch {
    buildCommit = null;
  }
  if (buildCommit === null) {
    try {
      const lines = readFileSync(eventsPath, "utf8").split("\n").filter(Boolean);
      for (const line of lines.reverse()) {
        try {
          const event = JSON.parse(line);
          if (event.build_commit) {
            buildCommit = event.build_dirty ? `${event.build_commit}+dirty` : event.build_commit;
            break;
          }
        } catch {
          // Ignore an unreadable line; keep looking at the product's own record.
        }
      }
    } catch {
      buildCommit = null;
    }
  }
  return buildCommit;
}

function productVersionLine(binPath) {
  if (!binPath) return null;
  const result = spawnSync(
    binPath,
    [
      "--version",
      "--ollama-host",
      OLLAMA_HOST,
      "--lm-studio-host",
      LM_STUDIO_HOST,
      "--base-url",
      BASE_URL,
    ],
    { encoding: "utf8" },
  );
  if (result.status !== 0) return null;
  const line = (result.stdout ?? "").trim().split("\n")[0];
  return line.length > 0 ? line : null;
}

async function collectMetadata({ sessionId, terminal, session, paths, runtime }) {
  let productSession = session;
  let productPaths = paths;
  if (!productSession && sessionId) {
    try {
      productSession = await fetchJson(`/api/sessions/${encodeURIComponent(sessionId)}`);
    } catch {
      productSession = null;
    }
  }
  if (!productPaths && sessionId) {
    try {
      productPaths = await fetchJson(`/api/sessions/${encodeURIComponent(sessionId)}/paths`);
    } catch {
      productPaths = null;
    }
  }
  if (!runtime) {
    try {
      runtime = await fetchJson("/api/runtime-status");
    } catch {
      runtime = null;
    }
  }
  const binPath =
    args.bin ?? runtime?.prerequisites?.commandagent_binary?.detail ?? null;
  const identity = productSession?.identity ?? null;
  const pins = identity?.pins ?? null;
  let buildCommit = null;
  if (productPaths?.run_records?.events && productPaths?.run_records?.summary) {
    buildCommit = readSummary(
      productPaths.run_records.events,
      productPaths.run_records.summary,
    );
  }
  let assurance = productSession?.assurance ?? null;
  if (assurance !== null && productSession?.assurance_reason) {
    assurance = `${assurance} (${productSession.assurance_reason})`;
  }
  const metadata = {
    schema_version: "commandagent.demo.recording/v1",
    kind: "gui",
    complete: terminal,
    end_reason: terminal ? "terminal_result" : "timeout",
    attempt: ATTEMPT,
    date: new Date().toISOString(),
    operating_system: `${platform()} ${release()} ${arch()}`,
    binary_version_line: productVersionLine(binPath),
    build_commit: buildCommit,
    provider: pins?.executor_provider ?? null,
    model: pins?.executor_model ?? null,
    planner_provider: pins?.planner_provider ?? null,
    planner_model: pins?.planner_model ?? null,
    confirmed_identity: identity,
    recorder_options: {
      base: BASE,
      out: OUT,
      model: MODEL,
      attempt: ATTEMPT,
      "timeout-ms": TIMEOUT_MS,
      ffmpeg: FFMPEG,
      metadata: METADATA,
      bin: args.bin ?? null,
      "ollama-host": OLLAMA_HOST,
      "lm-studio-host": LM_STUDIO_HOST,
      "base-url": BASE_URL,
    },
    delegated_run_arguments: "not shown by the product",
    tool_scope: findShownScope(),
    tool_scope_granted_tools: "not shown by the product",
    final_verdict: productSession?.verdict ?? null,
    status: productSession?.status ?? null,
    gate: productSession?.gate ?? null,
    stop_reason: productSession?.stop_reason ?? null,
    assurance,
    pacing_changes: pacingChanges,
    field_sources: {
      schema_version: "recorder",
      kind: "recorder",
      complete: "recorder",
      end_reason: "recorder",
      attempt: "recorder",
      date: "recorder",
      operating_system: "recorder",
      binary_version_line: "product",
      build_commit: "product",
      provider: "product",
      model: "product",
      planner_provider: "product",
      planner_model: "product",
      confirmed_identity: "product",
      recorder_options: "recorder",
      delegated_run_arguments: "recorder",
      tool_scope: "product",
      tool_scope_granted_tools: "recorder",
      final_verdict: "product",
      status: "product",
      gate: "product",
      stop_reason: "product",
      assurance: "product",
      pacing_changes: "recorder",
    },
  };
  writeFileSync(METADATA, `${JSON.stringify(metadata, null, 2)}\n`, "utf8");
  return metadata;
}

const browser = await chromium.launch();
const context = await browser.newContext({ viewport: { width: 1280, height: 800 }, deviceScaleFactor: 1, locale: "ja-JP" });
const page = await context.newPage();

// 1. overview with the first-run card
await page
  .goto(`${BASE}/`, { waitUntil: "networkidle", timeout: NETWORK_IDLE_TIMEOUT_MS })
  .catch(() => null);
await page.waitForTimeout(600);
await frame(page, 2.5, "gui-01-overview");

// 2. sample goal -> trial form
await page.getByRole("link", { name: /サンプル目標/ }).click();
await page.waitForLoadState("networkidle", { timeout: NETWORK_IDLE_TIMEOUT_MS }).catch(() => null);
await page.waitForTimeout(700);
await frame(page, 1.8, "gui-02-trial-form");
const modelInputs = page.locator('input[placeholder="正確なモデル ID"]');
for (let i = 0; i < (await modelInputs.count()); i += 1) {
  await modelInputs.nth(i).click();
  await modelInputs.nth(i).pressSequentially(MODEL, { delay: 35 });
}
await page.waitForTimeout(400);
await frame(page, 1.5, "gui-03-trial-form-filled");

// 3. Gate 1
await page.getByRole("button", { name: /契約と見積りを確認/ }).click();
await page.waitForSelector('[data-testid="gate-one-card"]');
await page.waitForTimeout(900);
await bringTopIntoView(page, '[data-testid="gate-one-card"]', 12);
await frame(page, 3.0);
await bringTopIntoView(page, ".gate-one-actions", 16);
await frame(page, 3.5, "gui-04-gate1");
await page.locator(".confirm-check input[type=checkbox]").check();
await page.waitForTimeout(500);
await frame(page, 1.2);
const sessionCreated = page
  .waitForResponse(
    (response) =>
      response.request().method() === "POST" &&
      new URL(response.url()).pathname.endsWith("/api/sessions"),
  )
  .catch(() => null);
await page.getByRole("button", { name: /確認して CLI を実行/ }).click();
let sessionId = null;
try {
  const createdResponse = await Promise.race([
    sessionCreated,
    page.waitForTimeout(15_000).then(() => null),
  ]);
  if (createdResponse) {
    const createdBody = await createdResponse.json();
    sessionId = createdBody?.id ?? null;
  }
} catch (error) {
  log("session creation response unavailable:", error?.name ?? String(error));
}
await waitForLaunchPage(page);
await scrollToProgress(page);
await frame(page, 2.0, "gui-05-gate2-start");
log("launched", page.url(), "session", sessionId);

// 4. Gate 2 progress: capture whenever the phase list changes
let lastPhases = "";
const started = Date.now();
let terminal = false;
while (Date.now() - started < TIMEOUT_MS) {
  await page.waitForTimeout(10_000);
  const state = await readMonitorState(page);
  if (state.terminal) {
    terminal = true;
    break;
  }
  if (state.phases !== lastPhases) {
    lastPhases = state.phases;
    await scrollToProgress(page);
    await frame(page, 1.4);
    log("phases:", state.phases, "elapsed", state.elapsed);
  }
}
log("terminal reached:", terminal);

if (terminal) {
  await page
    .waitForURL((url) => url.pathname.includes("/try/history/detail/"), {
      timeout: 60_000,
    })
    .catch(() => null);
  await waitForNavigationSettle(page);
  await page.waitForSelector('[data-testid="terminal-result-heading"]', { timeout: 60_000 }).catch(() => null);
  // 5. result
  await page.waitForTimeout(800);
  await frame(page, 2.0, "gui-06-result-top");
  const verdict = page.locator('[data-testid="terminal-result-heading"]');
  await verdict.scrollIntoViewIfNeeded();
  await page.evaluate(() => window.scrollBy(0, -120));
  await page.waitForTimeout(600);
  await frame(page, 4.0, "gui-07-result");
  const summaryButton = page.locator(".session-file-list button", { hasText: "summary.md" });
  if (await summaryButton.count()) {
    await summaryButton.first().click();
    await page.waitForSelector('[data-testid="document-content"]');
    await page.waitForTimeout(900);
    await bringTopIntoView(page, '[data-testid="trial-file-viewer"]', 12);
    await page.evaluate(() => {
      const content = document.querySelector('[data-testid="document-content"]');
      if (content !== null) content.scrollTop = 0;
    });
    await page.waitForTimeout(300);
    await frame(page, 3.0, "gui-08-summary");
  }
  await page.evaluate(() => window.scrollTo(0, document.body.scrollHeight));
  await page.waitForTimeout(500);
  await frame(page, 2.5, "gui-09-history");

  // 6. extensions catalog for the tutorial
  await page
    .goto(`${BASE}/assets/`, { waitUntil: "networkidle", timeout: NETWORK_IDLE_TIMEOUT_MS })
    .catch(() => null);
  await page.waitForTimeout(600);
  await page.screenshot({ path: join(OUT, "shots", "gui-10-extensions.png"), fullPage: true });
  await page
    .goto(`${BASE}/runs/`, { waitUntil: "networkidle", timeout: NETWORK_IDLE_TIMEOUT_MS })
    .catch(() => null);
  await page.waitForTimeout(600);
  await page.screenshot({ path: join(OUT, "shots", "gui-11-runs.png"), fullPage: true });
}
await browser.close();

if (!terminal) {
  await collectMetadata({ sessionId, terminal, session: null, paths: null, runtime: null });
  console.error(
    `the run did not end within ${TIMEOUT_MS} ms; no GIF was written, metadata written to ${METADATA}`,
  );
  process.exit(1);
}

// 7. assemble the GIF
const manifest = frames.map((f) => `file '${f.path}'\nduration ${f.duration.toFixed(3)}`);
manifest.push(`file '${frames[frames.length - 1].path}'`);
const listPath = join(OUT, "frames.txt");
writeFileSync(listPath, `${manifest.join("\n")}\n`);
const gif = join(OUT, "gui-demo.gif");
const filters =
  "fps=8,scale=1000:-1:flags=lanczos,split[a][b];[a]palettegen=max_colors=128:stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=4:diff_mode=rectangle";
const result = spawnSync(FFMPEG, ["-y", "-loglevel", "error", "-f", "concat", "-safe", "0", "-i", listPath, "-vf", filters, "-loop", "0", gif], { stdio: "inherit" });
if (result.status !== 0) throw new Error(`ffmpeg failed with ${result.status}`);
pacingChanges.push({
  by: "record_gui_demo.mjs",
  kind: "gif_timing",
  fps: 8,
  scale_width: 1000,
  frame_durations_seconds: frames.map((f) => f.duration),
});
const metadata = await collectMetadata({
  sessionId,
  terminal,
  session: null,
  paths: null,
  runtime: null,
});
log(
  "wrote",
  gif,
  "frames",
  frames.length,
  "total",
  frames.reduce((s, f) => s + f.duration, 0).toFixed(1),
  "s",
  "terminal",
  metadata.complete,
);
