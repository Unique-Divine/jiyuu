import { closeSync, constants, fstatSync, lstatSync, mkdirSync, openSync, readSync } from "node:fs";
import { constants as osConstants, homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { getSystemErrorName } from "node:util";

import { RELEASE_VERSION } from "./public-metadata.ts";

export const SERVICE_URL = "http://localhost";
export const CLIENT_VERSION_HEADER = "x-slack-mcp-client-version";
export const CLIENT_UPDATE_OPT_OUT_HEADER = "x-slack-mcp-no-update-check";
export const CLIENT_NO_UPSELL_HEADER = "x-slack-mcp-no-upsell";
export const READY_TIMEOUT_MS = 45_000;

export function servicePaths() {
  if (process.platform === "win32") {
    throw new Error("Slack MCP shared mode requires Unix sockets. Use --standalone.");
  }
  const home = resolve(process.env.BOKU_HOME || join(homedir(), ".boku"));
  const run = join(home, "slack-mcp", "run");
  return {
    home,
    run,
    socket: join(run, "mcp.sock"),
    log: join(run, "service.log"),
    newestVersion: join(run, "newest-version"),
    systemdEntry: join(run, "systemd-entry.ts"),
  };
}

export function errorCode(error: unknown) {
  return error instanceof Error && "code" in error ? error.code : undefined;
}

export function serviceDirectory(path: string) {
  mkdirSync(path, { recursive: true, mode: 0o700 });
  for (const directory of [dirname(dirname(path)), dirname(path), path]) {
    const info = lstatSync(directory);
    if (!info.isDirectory() || info.uid !== process.getuid!() || (info.mode & 0o022)) {
      throw new Error(`Slack MCP directory must be owned and writable only by you: ${directory}`);
    }
    if (directory === path && (info.mode & 0o777) !== 0o700) {
      throw new Error(`Slack MCP run directory must have mode 0700: ${path}`);
    }
  }
}

export function socketMetadata(path: string) {
  try {
    const info = lstatSync(path);
    if (!info.isSocket() || info.uid !== process.getuid!()) {
      throw new Error(`Slack MCP socket must be a Unix socket owned by you: ${path}`);
    }
    return info;
  } catch (error) {
    if (errorCode(error) !== "ENOENT") throw error;
  }
}

export async function socketListening(path: string) {
  if (!socketMetadata(path)) return false;
  const { createConnection } = await import("node:net");
  const listening = await new Promise<boolean>((resolve, reject) => {
    const client = createConnection(path);
    client.on("connect", () => {
      client.destroy();
      resolve(true);
    });
    client.on("error", (error) => {
      client.destroy();
      const code = errorCode(error);
      if (code === "ENOENT" || code === "ECONNREFUSED") resolve(false);
      else reject(new Error(`Slack MCP could not connect to the socket: ${path}`));
    });
    client.setTimeout(500, () => {
      client.destroy();
      reject(new Error(`Slack MCP timed out checking the socket: ${path}`));
    });
  });
  if (!listening) return false;
  // A service may have exited between connect and lstat.
  const info = socketMetadata(path);
  if (!info) return false;
  if ((info.mode & 0o777) !== 0o600) {
    throw new Error(`Slack MCP socket must have mode 0600: ${path}`);
  }
  return true;
}

export function openPrivateFile(path: string, flags: number) {
  const fd = openSync(path, flags | constants.O_NOFOLLOW | constants.O_NONBLOCK, 0o600);
  const info = fstatSync(fd);
  if (!info.isFile() || info.uid !== process.getuid!() || info.nlink !== 1 || (info.mode & 0o077)) {
    closeSync(fd);
    throw new Error(`Slack MCP file must be private and owned by you: ${path}`);
  }
  return fd;
}

export function recordedServiceVersion(path: string) {
  let fd: number | undefined;
  try {
    fd = openPrivateFile(path, constants.O_RDONLY);
    const buffer = Buffer.alloc(129);
    const length = readSync(fd, buffer);
    if (length > 0 && length < buffer.length) return buffer.toString("utf8", 0, length).trim();
  } catch {
    // Version history is advisory.
  } finally {
    if (fd !== undefined) closeSync(fd);
  }
}

let lockLibrary: ReturnType<typeof loadFlock> | undefined;

async function loadFlock() {
  const { dlopen, read } = await import("bun:ffi");
  const errno = { args: [], returns: "ptr" } as const;
  const flock = { args: ["int", "int"], returns: "int" } as const;
  const darwin = process.platform === "darwin";
  function libc() {
    if (darwin) return dlopen("/usr/lib/libSystem.B.dylib", { flock, __error: errno }).symbols;
    const linux = { flock, __errno_location: errno };
    try {
      return dlopen("libc.so.6", linux).symbols;
    } catch {
      return dlopen("libc.so", linux).symbols;
    }
  }
  const symbols = libc();
  const errnoAddress = "__error" in symbols ? symbols.__error : symbols.__errno_location;
  return (fd: number) => {
    const address = errnoAddress()!;
    // LOCK_EX | LOCK_NB. The kernel releases it even when the owner is killed.
    return symbols.flock(fd, 6) === 0 ? null : read.i32(address);
  };
}

export async function tryLock(path: string) {
  const flock = await (lockLibrary ??= loadFlock());
  const fd = openPrivateFile(path, constants.O_RDWR | constants.O_CREAT);
  const errno = flock(fd);
  if (errno === null) return () => closeSync(fd);
  closeSync(fd);
  if (errno !== osConstants.errno.EWOULDBLOCK) {
    throw new Error(`Slack MCP could not lock ${path}: ${errno > 0 ? getSystemErrorName(-errno) : "unknown error"}`);
  }
}

export async function acquireLock(path: string, deadline: number, failure: string) {
  for (;;) {
    const release = await tryLock(path);
    if (release) return release;
    if (performance.now() >= deadline) throw new Error(failure);
    await Bun.sleep(40);
  }
}

export type ServiceStatus = { version: string; pid: number; draining: boolean; drainTimedOut?: boolean; invocationId?: string };

export async function serviceStatus(paths: ReturnType<typeof servicePaths>, deadline: number): Promise<ServiceStatus | undefined> {
  while (performance.now() < deadline) {
    const socket = socketMetadata(paths.socket);
    if (!socket) return;
    if ((socket.mode & 0o777) !== 0o600 && !await socketListening(paths.socket)) return;
    const signal = AbortSignal.timeout(Math.min(1_000, Math.max(1, Math.ceil(deadline - performance.now()))));
    let response: Response;
    let info;
    try {
      response = await fetch(`${SERVICE_URL}/health`, { unix: paths.socket, redirect: "error", signal });
      info = await response.json().catch(error => {
        if (signal.aborted) throw error;
        return null;
      });
    } catch (error) {
      if (signal.aborted) continue;
      if (socketDisappeared(error)) return;
      throw new Error(`Slack MCP service health request failed. See ${paths.log} or journalctl --user -u slack-mcp.service`);
    }
    if (!response.ok || typeof info?.version !== "string" ||
      !Number.isSafeInteger(info.pid) || info.pid <= 0 || typeof info.draining !== "boolean") {
      throw new Error(`Slack MCP received an unexpected response from the socket: ${paths.socket}`);
    }
    if (info.version !== RELEASE_VERSION && !(await import("./jiyuuMcpInfo.ts")).parseVersion(info.version)) {
      throw new Error("Slack MCP service reported an invalid version");
    }
    return info;
  }
  throw new Error(`Slack MCP health probe exceeded the startup deadline. See ${paths.log} or journalctl --user -u slack-mcp.service`);
}

export function socketDisappeared(error: unknown) {
  return ["ECONNREFUSED", "ENOENT", "ECONNRESET", "EPIPE", "ConnectionClosed"].includes(String(errorCode(error)));
}
