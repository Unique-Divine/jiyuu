#!/usr/bin/env bun

import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { saveTokens } from "../lib/encrypted-credentials.ts";
import { fixtureCredentialStore } from "../lib/credential-store-fixture.ts";

const PKG = "@uniquedivine/mcp-slack";
const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "..");
const strictPublished = process.argv.includes("--strict-published");
const PUBLISHED_SPEC = `${PKG}@latest`;
const localVersion = JSON.parse(readFileSync(join(repoRoot, "package.json"), "utf8")).version;

type ProbeOptions = { cwd?: string; env?: NodeJS.ProcessEnv; preload?: string };

function runNpx(args: string[], options: ProbeOptions = {}) {
  const cmdArgs = ["-y", PUBLISHED_SPEC, ...args];
  const result = spawnSync("npx", cmdArgs, {
    cwd: options.cwd,
    env: options.env,
    encoding: "utf8",
    timeout: 120000,
  });

  return {
    args: cmdArgs.join(" "),
    status: result.status,
    stdout: (result.stdout || "").trim(),
    stderr: (result.stderr || "").trim(),
    error: result.error,
  };
}

function isTransientNpmNetworkFailure(result: ReturnType<typeof runNpx>) {
  const text = `${result.stderr || ""}\n${result.stdout || ""}`;
  return /\b(ETIMEDOUT|ECONNRESET|EAI_AGAIN|ENOTFOUND)\b/i.test(text) ||
    /npm error network/i.test(text) ||
    /request to .* failed/i.test(text);
}

function runNpxWithRetry(args: string[], options: ProbeOptions = {}, attempts = 3) {
  let lastResult: ReturnType<typeof runNpx> | undefined;
  for (let attempt = 1; attempt <= attempts; attempt += 1) {
    lastResult = runNpx(args, options);
    if (!isTransientNpmNetworkFailure(lastResult) || attempt === attempts) {
      return lastResult;
    }
    console.log(
      `warning: transient npm network failure while running npx ${lastResult.args}; retrying (${attempt}/${attempts - 1})`
    );
  }
  if (!lastResult) throw new Error("Install probe needs at least one attempt");
  return lastResult;
}

function assert(condition: unknown, message: string, details = "") {
  if (!condition) {
    const suffix = details ? `\n${details}` : "";
    throw new Error(`${message}${suffix}`);
  }
}

function printResult(label: string, result: ReturnType<typeof runNpx>) {
  console.log(`\n[${label}] npx ${result.args}`);
  console.log(`exit=${result.status}`);
  if (result.stdout) {
    console.log("stdout:");
    console.log(result.stdout);
  }
  if (result.stderr) {
    console.log("stderr:");
    console.log(result.stderr);
  }
}

function runLocalSetupStatus(options: ProbeOptions = {}) {
  const result = spawnSync("bun", [join(repoRoot, "scripts/setup-wizard.ts"), "--status"], {
    cwd: repoRoot,
    env: options.env,
    encoding: "utf8",
    timeout: 120000,
  });

  return {
    args: "bun scripts/setup-wizard.ts --status",
    status: result.status,
    stdout: (result.stdout || "").trim(),
    stderr: (result.stderr || "").trim(),
    error: result.error,
  };
}

function runLocalDoctor(options: ProbeOptions = {}) {
  const preload = options.preload ? ["--preload", options.preload] : [];
  const result = spawnSync("bun", [...preload, join(repoRoot, "scripts/setup-wizard.ts"), "--doctor"], {
    cwd: repoRoot,
    env: options.env,
    encoding: "utf8",
    timeout: 120000,
  });

  return {
    args: "bun scripts/setup-wizard.ts --doctor",
    status: result.status,
    stdout: (result.stdout || "").trim(),
    stderr: (result.stderr || "").trim(),
    error: result.error,
  };
}

function main() {
  const testHome = mkdtempSync(join(tmpdir(), "slack-mcp-install-check-"));
  const restoreStore = fixtureCredentialStore();

  // Force a clean environment so --status reflects missing credentials.
  const env: NodeJS.ProcessEnv = { ...process.env, HOME: testHome, USERPROFILE: testHome };
  delete env.SLACK_TOKEN;
  delete env.SLACK_COOKIE;

  try {
    const versionResult = runNpxWithRetry(["--version"], { cwd: testHome, env });
    printResult("version", versionResult);
    assert(
      versionResult.status === 0,
      "Expected --version to exit 0",
      versionResult.stderr || versionResult.stdout,
    );
    const publishedMatchesLocal = versionResult.stdout.includes(localVersion);
    if (strictPublished) {
      assert(
        publishedMatchesLocal,
        `Expected published npx version to match local ${localVersion}`,
        versionResult.stdout,
      );
    } else if (!publishedMatchesLocal) {
      console.log(
        `warning: npx resolved ${versionResult.stdout || "unknown"} while local version is ${localVersion}; strict published checks are deferred until publish.`
      );
    }

    const helpResult = runNpxWithRetry(["--help"], { cwd: testHome, env });
    printResult("help", helpResult);
    assert(
      helpResult.status === 0,
      "Expected --help to exit 0",
      helpResult.stderr || helpResult.stdout,
    );

    const statusResult = runNpxWithRetry(["--status"], { cwd: testHome, env });
    printResult("status", statusResult);
    assert(
      statusResult.status !== 0,
      "Expected --status to exit non-zero when credentials are missing",
      statusResult.stderr || statusResult.stdout,
    );
    if (strictPublished) {
      assert(
        !statusResult.stderr.includes("Attempting Chrome auto-extraction"),
        "Expected npx --status to be read-only without auto-extraction side effects",
        statusResult.stderr,
      );
    } else if (statusResult.stderr.includes("Attempting Chrome auto-extraction")) {
      console.log("warning: published npx --status still has extraction side effects; re-run with --strict-published after publish.");
    }

    const localStatusResult = runLocalSetupStatus({ env });
    printResult("local-status", localStatusResult);
    assert(
      localStatusResult.status !== 0,
      "Expected local --status to exit non-zero when credentials are missing",
      localStatusResult.stderr || localStatusResult.stdout,
    );
    assert(
      !localStatusResult.stderr.includes("Attempting Chrome auto-extraction"),
      "Expected local --status to be read-only without auto-extraction side effects",
      localStatusResult.stderr,
    );

    const localDoctorMissingResult = runLocalDoctor({ env });
    printResult("local-doctor-missing", localDoctorMissingResult);
    assert(
      localDoctorMissingResult.status === 1,
      "Expected local --doctor to exit 1 when credentials are missing",
      localDoctorMissingResult.stderr || localDoctorMissingResult.stdout,
    );

    const invalidEnv = {
      ...env,
      SLACK_TOKEN: "xoxc-invalid-token",
      SLACK_COOKIE: "xoxd-invalid-cookie",
    };
    const localDoctorInvalidResult = runLocalDoctor({ env: invalidEnv });
    printResult("local-doctor-invalid", localDoctorInvalidResult);
    assert(
      localDoctorInvalidResult.status === 1,
      "Expected local --doctor to ignore legacy environment credentials",
      localDoctorInvalidResult.stderr || localDoctorInvalidResult.stdout,
    );

    saveTokens("xoxc-synthetic-token", "xoxd-synthetic-cookie");
    const preload = join(testHome, "disable-network.ts");
    writeFileSync(preload, 'globalThis.fetch = async () => { throw new Error("test offline"); };');
    const localDoctorRuntimeResult = runLocalDoctor({ env, preload });
    printResult("local-doctor-runtime", localDoctorRuntimeResult);
    assert(
      localDoctorRuntimeResult.status === 3,
      "Expected local --doctor to exit 3 when runtime connectivity fails",
      localDoctorRuntimeResult.stderr || localDoctorRuntimeResult.stdout,
    );

    console.log("\nInstall flow verification passed.");
  } finally {
    restoreStore();
    rmSync(testHome, { recursive: true, force: true });
  }
}

main();
