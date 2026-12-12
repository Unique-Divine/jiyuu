import {
  closeSync, constants, mkdirSync, readFileSync, realpathSync, renameSync,
  symlinkSync, unlinkSync, writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { EDIT_AGE_ENV } from "./edit-age.ts";
import { RELEASE_VERSION } from "./public-metadata.ts";
import {
  acquireLock, CLIENT_VERSION_HEADER, errorCode, openPrivateFile, READY_TIMEOUT_MS, SERVICE_URL,
  serviceDirectory, servicePaths, serviceStatus, socketDisappeared, tryLock, type ServiceStatus,
} from "./service-paths.ts";

const cli = join(import.meta.dir, "../src/cli.ts");
const UNIT = "slack-mcp.service";
type Paths = ReturnType<typeof servicePaths>;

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
    const child = Bun.spawn(["systemctl", "--user", ...args], {
      stdout: "ignore", stderr: "ignore", timeout: Math.max(1, Math.ceil(timeout)),
    });
    if (await child.exited !== 0) throw new Error(failure);
  } catch {
    throw new Error(failure);
  }
}

async function pointUnitAtClient(paths: Paths) {
  try {
    const current = realpathSync(paths.systemdEntry);
    if (current === cli) return;
    const { version } = JSON.parse(readFileSync(join(dirname(current), "../package.json"), "utf8"));
    if (typeof version === "string" && version !== RELEASE_VERSION) {
      const { isNewer } = await import("./jiyuuMcpInfo.ts");
      if (isNewer(version, RELEASE_VERSION)) return;
    }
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
    await pointUnitAtClient(paths);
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

function lockStartup(paths: Paths, deadline: number) {
  return acquireLock(join(paths.run, "start.lock"), deadline,
    `Slack MCP timed out waiting for the startup lock. See ${paths.log} or journalctl --user -u ${UNIT}`);
}

function startDetached(paths: Paths) {
  const fd = openPrivateFile(paths.log, constants.O_WRONLY | constants.O_APPEND | constants.O_CREAT);
  try {
    const env = { ...process.env };
    delete env[EDIT_AGE_ENV];
    const child = Bun.spawn([process.execPath, "--no-env-file", cli, "serve"], {
      detached: true,
      env,
      stdio: ["ignore", fd, fd],
    });
    child.unref();
    return child.exited.then(() => {}, () => {});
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

async function usable(status: ServiceStatus | undefined) {
  if (!status || status.draining) return false;
  if (status.version === RELEASE_VERSION) return true;
  return !(await import("./jiyuuMcpInfo.ts")).isNewer(RELEASE_VERSION, status.version);
}

async function serviceLockHeld(paths: Paths) {
  const release = await tryLock(join(paths.run, "serve.lock"));
  release?.();
  return release === undefined;
}

export async function connectOrStart(paths: Paths) {
  serviceDirectory(paths.run);
  if (await usable(await serviceStatus(paths))) return;

  const deadline = performance.now() + READY_TIMEOUT_MS;
  const release = await lockStartup(paths, deadline);
  try {
    let status = await serviceStatus(paths);
    if (await usable(status)) return;
    const managed = installed(paths);
    const logs = managed ? `journalctl --user -u ${UNIT}` : paths.log;
    if (managed) await pointUnitAtClient(paths);
    let replacingPid: number | undefined;
    // A foreground launch or systemd restart may already own the socket lock.
    while (status || await serviceLockHeld(paths)) {
      if (await usable(status)) return;
      if (status?.drainTimedOut) {
        throw new Error(`Slack MCP could not drain the older service while requests were active. See ${logs}`);
      }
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
      if (await usable(status)) return;
      if (status && !status.draining) {
        throw new Error(`Slack MCP started an older service version ${status.version}. See ${logs}`);
      }
      if (exited && !await serviceLockHeld(paths)) throw new Error(`Slack MCP service exited before opening its socket. See ${logs}`);
      await Bun.sleep(40);
    }
    throw new Error(`Slack MCP timed out waiting for the service socket. See ${logs}`);
  } finally {
    release();
  }
}
