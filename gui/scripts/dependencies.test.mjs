import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const guiRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const swcPackages = [
  "@next/swc-darwin-arm64",
  "@next/swc-darwin-x64",
  "@next/swc-linux-arm64-gnu",
  "@next/swc-linux-arm64-musl",
  "@next/swc-linux-x64-gnu",
  "@next/swc-linux-x64-musl",
  "@next/swc-win32-arm64-msvc",
  "@next/swc-win32-x64-msvc",
];
const minimumSemver = "7.8.6";

test("next versions agree across package.json and the lockfile", async () => {
  const { manifest, lockfile } = await loadDependencies();
  const expected = manifest.dependencies.next;

  assert.equal(expected, "16.5.3");
  assert.equal(lockfile.packages[""].dependencies.next, expected, "root lockfile dependency");
  assert.equal(lockfile.packages["node_modules/next"].version, expected, "installed next");
});

test("all eight @next/swc packages match the next version", async () => {
  const { manifest, lockfile } = await loadDependencies();
  const nextVersion = manifest.dependencies.next;

  for (const name of swcPackages) {
    const entry = lockfile.packages[`node_modules/${name}`];
    assert.ok(entry, `${name} is present in the lockfile`);
    assert.equal(entry.version, nextVersion, `${name} version`);
  }
  assert.deepEqual(
    Object.keys(lockfile.packages["node_modules/next"].optionalDependencies)
      .filter((name) => name.startsWith("@next/swc-"))
      .sort(),
    swcPackages.map((name) => name).sort(),
    "next optional swc dependencies",
  );
  for (const name of swcPackages) {
    assert.equal(
      lockfile.packages["node_modules/next"].optionalDependencies[name],
      nextVersion,
      `${name} optional dependency version`,
    );
  }
});

test("semver in the lockfile meets the minimum version", async () => {
  const { lockfile } = await loadDependencies();
  const version = lockfile.packages["node_modules/semver"].version;

  assert.ok(
    compareVersions(version, minimumSemver) >= 0,
    `semver ${version} must be at least ${minimumSemver}`,
  );
});

async function loadDependencies() {
  const manifest = JSON.parse(await readFile(resolve(guiRoot, "package.json"), "utf8"));
  const lockfile = JSON.parse(await readFile(resolve(guiRoot, "package-lock.json"), "utf8"));
  return { manifest, lockfile };
}

function compareVersions(left, right) {
  const leftParts = left.split(".").map(Number);
  const rightParts = right.split(".").map(Number);
  for (let index = 0; index < Math.max(leftParts.length, rightParts.length); index += 1) {
    const difference = (leftParts[index] ?? 0) - (rightParts[index] ?? 0);
    if (difference !== 0) {
      return difference;
    }
  }
  return 0;
}
