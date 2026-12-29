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
const MANAGED_SOCKET_WAIT_MS = 2_000;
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

async function installed(paths: Paths, deadline: number) {
  if (process.platform !== "linux") return false;
  try {
    if (!readFileSync(unitPath(), "utf8").split("\n").includes(environmentLine(paths))) return false;
  } catch (error) {
    if (errorCode(error) === "ENOENT") return false;
    throw new Error(`Slack MCP could not read the user unit at ${unitPath()}`);
  }
  const state = await commandOutput(["systemctl", "--user", "is-enabled", UNIT], systemdTimeout(deadline));
  return state === "enabled" || state === "enabled-runtime";
}

function systemdTimeout(deadline: number) {
  return Math.min(5_000, Math.max(1, Math.ceil(deadline - performance.now())));
}

async function commandOutput(args: string[], timeout: number) {
  try {
    const child = Bun.spawn(args, { stderr: "ignore", stdout: "pipe", timeout });
    const [code, output] = await Promise.all([child.exited, new Response(child.stdout).text()]);
    if (code === 0) return output.trim();
  } catch {
    // A missing executable or user manager is handled by the caller.
  }
}

async function systemctl(args: string[], timeout: number, failure: string) {
  const output = await commandOutput(["systemctl", "--user", ...args], timeout);
  if (output === undefined) throw new Error(failure);
  return output;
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
    const linger = await commandOutput(["loginctl", "show-user", String(process.getuid!()), "--property=Linger", "--value"], 2_000);
    if (linger === "no") console.log("Slack MCP stops after logout unless user lingering is enabled.");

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
    delete env.JIYUU_MCP_NO_UPDATE_CHECK;
    delete env.SLACK_MCP_NO_UPSELL;
    delete env.INVOCATION_ID;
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

async function waitForManagedExit(previous: ServiceStatus, deadline: number) {
  const failure = `Slack MCP could not observe the old systemd invocation exit. See journalctl --user -u ${UNIT}`;
  while (performance.now() < deadline) {
    const state = await systemctl(["show", UNIT, "--property=MainPID,InvocationID,ActiveState"],
      systemdTimeout(deadline), failure);
    const fields = new URLSearchParams(state.split("\n").join("&"));
    const sameInvocation = previous.invocationId && fields.get("InvocationID") === previous.invocationId;
    const stopped = ["inactive", "failed"].includes(fields.get("ActiveState") ?? "");
    if (Number(fields.get("MainPID")) !== previous.pid && (!sameInvocation || stopped)) return;
    await Bun.sleep(40);
  }
  throw new Error(failure);
}

export async function connectOrStart(paths: Paths, deadline: number) {
  serviceDirectory(paths.run);
  if (await usable(await serviceStatus(paths, deadline))) return;

  const release = await lockStartup(paths, deadline);
  try {
    let status = await serviceStatus(paths, deadline);
    if (await usable(status)) return;
    const managed = await installed(paths, deadline);
    let logs = managed ? `journalctl --user -u ${UNIT}` : paths.log;
    if (managed) await pointUnitAtClient(paths);
    let replacing: ServiceStatus | undefined;
    // A foreground launch or systemd restart may already own the socket lock.
    while (status || await serviceLockHeld(paths)) {
      if (await usable(status)) return;
      if (status?.drainTimedOut) {
        throw new Error(`Slack MCP could not drain the older service while requests were active. See ${logs}`);
      }
      if (performance.now() >= deadline) {
        const step = replacing ? "draining" : "waiting for";
        throw new Error(`Slack MCP timed out ${step} the service. See ${logs}`);
      }
      if (status && status.pid !== replacing?.pid) {
        replacing = status;
        if (!status.draining) await requestDrain(paths);
      }
      await Bun.sleep(40);
      status = await serviceStatus(paths, deadline);
    }

    let exited = false;
    let managedSocketDeadline: number | undefined;
    function launchDetached(reason?: string) {
      if (reason) console.error(`Slack MCP ${reason}. Trying detached startup.`);
      logs = paths.log;
      try {
        void startDetached(paths).then(() => { exited = true; });
      } catch {
        throw new Error(`Slack MCP could not launch the detached service. See ${logs}`);
      }
    }

    if (managed) {
      let readyToStart = true;
      try {
        if (replacing) await waitForManagedExit(replacing, deadline);
      } catch (error) {
        if (performance.now() >= deadline) throw error;
        readyToStart = false;
      }
      if (readyToStart && await usable(await serviceStatus(paths, deadline))) return;
      const started = readyToStart &&
        await commandOutput(["systemctl", "--user", "start", UNIT], systemdTimeout(deadline)) !== undefined;
      if (started) {
        managedSocketDeadline = Math.min(performance.now() + MANAGED_SOCKET_WAIT_MS, deadline - 1_000);
      } else {
        if (performance.now() >= deadline) throw new Error(`Slack MCP could not start the user unit. See ${logs}`);
        launchDetached("could not start the user unit");
      }
    } else {
      launchDetached();
    }

    while (performance.now() < deadline) {
      status = await serviceStatus(paths, deadline);
      if (await usable(status)) return;
      if (status && !status.draining) {
        throw new Error(`Slack MCP started an older service version ${status.version}. See ${logs}`);
      }
      if (managedSocketDeadline !== undefined && performance.now() >= managedSocketDeadline) {
        managedSocketDeadline = undefined;
        launchDetached("user unit started without opening its socket");
      }
      if (exited && !await serviceLockHeld(paths)) throw new Error(`Slack MCP service exited before opening its socket. See ${logs}`);
      await Bun.sleep(40);
    }
    throw new Error(`Slack MCP timed out waiting for the service socket. See ${logs}`);
  } finally {
    release();
  }
}
