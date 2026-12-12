import { spawn, execFile } from "node:child_process";
import {
  closeSync, constants, mkdirSync, readFileSync, realpathSync, renameSync,
  symlinkSync, unlinkSync, writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { isNewer, parseVersion } from "./jiyuuMcpInfo.ts";
import { RELEASE_VERSION } from "./public-metadata.ts";
import {
  acquireLock, CLIENT_VERSION_HEADER, errorCode, openPrivateFile, READY_TIMEOUT_MS, SERVICE_URL,
  serviceDirectory, servicePaths, socketListening, tryLock,
} from "./service-paths.ts";

const exec = promisify(execFile);
const cli = fileURLToPath(new URL("../src/cli.ts", import.meta.url));
const UNIT = "slack-mcp.service";
type Paths = ReturnType<typeof servicePaths>;
type Status = { version: string; pid: number; draining: boolean };

function unitPath() {
  const config = process.env.XDG_CONFIG_HOME || join(homedir(), ".config");
  return resolve(config, "systemd", "user", UNIT);
}

function unitQuote(value: string) {
  if (/[\x00-\x1f\x7f]/.test(value)) throw new Error("Slack MCP unit paths must be printable");
  return `"${value.replaceAll("\\", "\\\\").replaceAll('"', '\\"').replaceAll("%", "%%")}"`;
}

function environmentLine(paths: Paths) {
  return `Environment=${unitQuote(`BOKU_HOME=${paths.home}`)}`;
}

function installed(paths: Paths) {
  if (process.platform !== "linux") return false;
  try {
    return readFileSync(unitPath(), "utf8").split("\n").includes(environmentLine(paths));
  } catch (error) {
    if (errorCode(error) === "ENOENT") return false;
    throw new Error(`Slack MCP could not read the user unit at ${unitPath()}`);
  }
}

async function systemctl(args: string[], timeout: number, failure: string) {
  try {
    await exec("systemctl", ["--user", ...args], { timeout: Math.max(1, Math.ceil(timeout)) });
  } catch {
    throw new Error(failure);
  }
}

function pointUnitAtClient(paths: Paths) {
  try {
    const current = realpathSync(paths.systemdEntry);
    const { version } = JSON.parse(readFileSync(join(dirname(current), "../package.json"), "utf8"));
    if (typeof version === "string" && isNewer(version, RELEASE_VERSION)) return;
    if (current === cli) return;
  } catch {
    // A removed package or a fresh install needs a new entry point.
  }
  const temp = join(paths.run, `systemd-entry-${crypto.randomUUID()}.ts`);
  symlinkSync(cli, temp);
  try {
    renameSync(temp, paths.systemdEntry);
  } finally {
    removeTemp(temp);
  }
}

function removeTemp(path: string) {
  try {
    unlinkSync(path);
  } catch (error) {
    if (errorCode(error) !== "ENOENT") throw error;
  }
}

export async function installService() {
  if (process.platform !== "linux") throw new Error("Slack MCP service install requires systemd on Linux");
  const paths = servicePaths();
  serviceDirectory(paths.run);
  const release = await lockStartup(paths, performance.now() + READY_TIMEOUT_MS);
  const unit = unitPath();
  try {
    pointUnitAtClient(paths);
    // Bunx may put the installed entry point in a cache that is cleared on reboot.
    const launch = 'if [ -f "$1" ]; then exec "$2" --no-env-file "$1" serve; fi; exec "$2" x --bun @uniquedivine/mcp-slack@latest serve';
    const contents = `[Unit]
Description=Slack MCP shared service

[Service]
ExecStart=:/bin/sh -c ${unitQuote(launch)} slack-mcp ${unitQuote(paths.systemdEntry)} ${unitQuote(process.execPath)}
${environmentLine(paths)}
UMask=0077
Restart=on-failure

[Install]
WantedBy=default.target
`;
    mkdirSync(dirname(unit), { recursive: true, mode: 0o700 });
    const temp = join(dirname(unit), `.${UNIT}-${crypto.randomUUID()}`);
    try {
      writeFileSync(temp, contents, { flag: "wx", mode: 0o600 });
      renameSync(temp, unit);
    } finally {
      removeTemp(temp);
    }
    for (const args of [["daemon-reload"], ["enable", UNIT]]) {
      await systemctl(args, 15_000, `Slack MCP unit written to ${unit}, but systemctl ${args[0]} failed`);
    }
    console.log(`Enabled ${UNIT} at ${unit}`);
  } finally {
    release();
  }
}

async function serviceStatus(paths: Paths): Promise<Status | undefined> {
  if (!await socketListening(paths.socket)) return;
  let response: Response;
  try {
    response = await fetch(`${SERVICE_URL}/health`, {
      unix: paths.socket,
      redirect: "error",
      signal: AbortSignal.timeout(1_000),
    });
  } catch (error) {
    if (socketDisappeared(error)) return;
    throw new Error(`Slack MCP service health request failed. See ${paths.log} or journalctl --user -u ${UNIT}`);
  }
  const info = await response.json().catch(() => null);
  if (!response.ok || typeof info?.version !== "string" || !parseVersion(info.version) ||
    !Number.isSafeInteger(info.pid) || info.pid <= 0 || typeof info.draining !== "boolean") {
    throw new Error(`Slack MCP received an unexpected response from the socket: ${paths.socket}`);
  }
  return info;
}

export function socketDisappeared(error: unknown) {
  return ["ECONNREFUSED", "ENOENT", "ECONNRESET", "EPIPE", "ConnectionClosed"].includes(String(errorCode(error)));
}

function lockStartup(paths: Paths, deadline: number) {
  return acquireLock(join(paths.run, "start.lock"), deadline,
    `Slack MCP timed out waiting for the startup lock. See ${paths.log} or journalctl --user -u ${UNIT}`);
}

function startDetached(paths: Paths) {
  const fd = openPrivateFile(paths.log, constants.O_WRONLY | constants.O_APPEND | constants.O_CREAT);
  try {
    const child = spawn(process.execPath, ["--no-env-file", cli, "serve"], {
      detached: true,
      stdio: ["ignore", fd, fd],
    });
    const finished = new Promise<void>(resolve => {
      child.once("exit", () => resolve());
      child.once("error", () => resolve());
    });
    child.unref();
    return finished;
  } finally {
    closeSync(fd);
  }
}

async function requestDrain(paths: Paths) {
  let response: Response;
  try {
    response = await fetch(`${SERVICE_URL}/drain`, {
      method: "POST",
      unix: paths.socket,
      redirect: "error",
      headers: { [CLIENT_VERSION_HEADER]: RELEASE_VERSION },
      signal: AbortSignal.timeout(1_000),
    });
  } catch (error) {
    if (socketDisappeared(error)) return;
    throw new Error(`Slack MCP could not drain the older service. See ${paths.log} or journalctl --user -u ${UNIT}`);
  }
  if (!response.ok && response.status !== 409) {
    throw new Error(`Slack MCP service rejected the drain request. See ${paths.log} or journalctl --user -u ${UNIT}`);
  }
}

function usable(status: Status | undefined) {
  return status && !status.draining && !isNewer(RELEASE_VERSION, status.version);
}

function serviceLockHeld(paths: Paths) {
  const release = tryLock(join(paths.run, "serve.lock"));
  release?.();
  return release === undefined;
}

export async function connectOrStart(paths: Paths) {
  serviceDirectory(paths.run);
  if (usable(await serviceStatus(paths))) return;

  const deadline = performance.now() + READY_TIMEOUT_MS;
  const release = await lockStartup(paths, deadline);
  try {
    let status = await serviceStatus(paths);
    if (usable(status)) return;
    const managed = installed(paths);
    const logs = managed ? `journalctl --user -u ${UNIT}` : paths.log;
    if (managed) pointUnitAtClient(paths);
    let replacingPid: number | undefined;
    // A foreground launch or systemd restart may already own the socket lock.
    while (status || serviceLockHeld(paths)) {
      if (usable(status)) return;
      if (performance.now() >= deadline) {
        const step = replacingPid ? "draining" : "waiting for";
        throw new Error(`Slack MCP timed out ${step} the service. See ${logs}`);
      }
      if (status && status.pid !== replacingPid) {
        replacingPid = status.pid;
        if (!status.draining) await requestDrain(paths);
      }
      await Bun.sleep(40);
      status = await serviceStatus(paths);
    }

    let exited = false;
    if (managed) {
      await systemctl([replacingPid ? "restart" : "start", UNIT], deadline - performance.now(),
        `Slack MCP could not start the user unit. See ${logs}`);
    } else {
      try {
        const finished = startDetached(paths);
        void finished.then(() => { exited = true; });
      } catch {
        throw new Error(`Slack MCP could not launch the detached service. See ${logs}`);
      }
    }

    while (performance.now() < deadline) {
      status = await serviceStatus(paths);
      if (usable(status)) return;
      if (status && !status.draining) {
        throw new Error(`Slack MCP started an older service version ${status.version}. See ${logs}`);
      }
      if (exited && !serviceLockHeld(paths)) throw new Error(`Slack MCP service exited before opening its socket. See ${logs}`);
      await Bun.sleep(40);
    }
    throw new Error(`Slack MCP timed out waiting for the service socket. See ${logs}`);
  } finally {
    release();
  }
}
