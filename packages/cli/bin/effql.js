#!/usr/bin/env node
// Launches the native effql binary for this platform.
//
// Resolution order:
//   1. EFFQL_BINARY environment variable
//   2. the @effql/cli-<platform>-<arch> package installed as an optional dependency
//   3. a local cargo build (target/release, then target/debug) when run from the effql repository
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const exe = process.platform === "win32" ? "effql.exe" : "effql";

export const PLATFORM_PACKAGES = {
  "darwin-arm64": "@effql/cli-darwin-arm64",
  "darwin-x64": "@effql/cli-darwin-x64",
  "linux-arm64": "@effql/cli-linux-arm64",
  "linux-x64": "@effql/cli-linux-x64",
  "win32-x64": "@effql/cli-win32-x64",
};

function resolveBinary() {
  if (process.env.EFFQL_BINARY) {
    return process.env.EFFQL_BINARY;
  }

  const key = `${process.platform}-${process.arch}`;
  const packageName = PLATFORM_PACKAGES[key];

  if (packageName !== undefined) {
    try {
      return require.resolve(`${packageName}/bin/${exe}`);
    } catch {
      // Not installed; fall through to a local build.
    }
  }

  const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
  for (const profile of ["release", "debug"]) {
    const candidate = join(repoRoot, "target", profile, exe);
    if (existsSync(candidate)) {
      return candidate;
    }
  }

  const supported = Object.keys(PLATFORM_PACKAGES).join(", ");
  throw new Error(
    packageName === undefined
      ? `effql has no prebuilt binary for ${key}. Supported: ${supported}. Build from source with \`cargo install effql\` and set EFFQL_BINARY.`
      : `Could not find ${packageName}. Reinstall @effql/cli without --no-optional / --omit=optional, or set EFFQL_BINARY.`,
  );
}

let binary;
try {
  binary = resolveBinary();
} catch (error) {
  console.error(`effql: ${error instanceof Error ? error.message : String(error)}`);
  process.exit(1);
}

const result = spawnSync(binary, process.argv.slice(2), {
  stdio: "inherit",
  env: {
    ...process.env,
    // The PGlite shadow database runs in Node through this helper.
    EFFQL_NODE: process.env.EFFQL_NODE ?? process.execPath,
    EFFQL_PGLITE_HELPER:
      process.env.EFFQL_PGLITE_HELPER ??
      join(dirname(fileURLToPath(import.meta.url)), "pglite-server.mjs"),
  },
});

if (result.error) {
  console.error(`effql: failed to run ${binary}: ${result.error.message}`);
  process.exit(1);
}

if (result.signal) {
  process.kill(process.pid, result.signal);
}

process.exit(result.status ?? 1);
