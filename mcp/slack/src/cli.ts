#!/usr/bin/env bun
/**
 * slack-mcp package entrypoint dispatcher.
 *
 * Supports:
 * - shared service, stdio bridge, and standalone server
 * - web/http server modes
 * - setup wizard and its status/help/version flags
 */

const args = process.argv.slice(2);
const firstArg = args[0];

const WIZARD_ARGS = new Set([
  "--setup", "setup",
  "--status", "status",
  "--doctor", "doctor", "--migrate",
  "--version", "-v",
  "--help", "-h", "help",
]);

if (args.length === 0 || firstArg === "--standalone" || firstArg === "serve" || firstArg === "service") {
  try {
    if (args.length === 0) {
      await (await import("./stdio-bridge.ts")).runBridge();
    } else if (args.length === 1 && firstArg === "--standalone") {
      await (await import("./server.ts")).runStandalone();
    } else if (args.length === 1 && firstArg === "serve") {
      await (await import("./service.ts")).runService();
    } else if (args.length === 2 && firstArg === "service" && args[1] === "install") {
      if (process.env.SLACK_TOKEN || process.env.SLACK_COOKIE) {
        const { credentialStatus } = await import("../lib/encrypted-credentials.ts");
        if (!credentialStatus().available) {
          throw new Error("Slack MCP requires an encrypted profile. Run --migrate --from environment before service install.");
        }
      }
      await (await import("../lib/service-launch.ts")).installService();
    } else {
      throw new Error("Slack MCP usage: slack-mcp [--standalone | serve | service install]");
    }
  } catch (error) {
    const detail = error instanceof Error && error.message.startsWith("Slack MCP")
      ? error.message
      : "Slack MCP startup failed";
    console.error(detail);
    process.exitCode = 1;
  }
} else {
  const { join } = await import("node:path");
  const __dirname = import.meta.dir;
  let scriptPath = join(__dirname, "server.ts");
  let scriptArgs = args;

  if (firstArg === "web") {
    scriptPath = join(__dirname, "web-server.ts");
    scriptArgs = args.slice(1);
  } else if (firstArg === "http") {
    scriptPath = join(__dirname, "server-http.ts");
    scriptArgs = args.slice(1);
  } else if (firstArg === "--apply-template" || firstArg === "apply-template") {
    scriptPath = join(__dirname, "../scripts/apply-template.ts");
    scriptArgs = args.slice(1);
  } else if (firstArg === "--refresh-tokens" || firstArg === "refresh-tokens") {
    scriptPath = join(__dirname, "../scripts/token-cli.ts");
    scriptArgs = ["auto"];
  } else if (WIZARD_ARGS.has(firstArg)) {
    scriptPath = join(__dirname, "../scripts/setup-wizard.ts");
    scriptArgs = args;
  }

  const { spawn } = await import("node:child_process");
  const child = spawn(process.execPath, [scriptPath, ...scriptArgs], {
    stdio: "inherit",
    env: process.env,
  });

  child.on("error", (error) => {
    console.error(`Failed to start ${scriptPath}: ${error.message}`);
    process.exit(1);
  });

  child.on("exit", (code, signal) => {
    if (signal) {
      process.kill(process.pid, signal);
      return;
    }
    process.exit(code ?? 0);
  });
}
