import { dlopen } from "bun:ffi";
import { closeSync, constants, fstatSync, lstatSync, mkdirSync, openSync } from "node:fs";
import { createConnection } from "node:net";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";

export const SERVICE_URL = "http://localhost";
export const CLIENT_VERSION_HEADER = "x-slack-mcp-client-version";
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

const flockSignature = { flock: { args: ["int", "int"], returns: "int" } } as const;
let lockLibrary: ReturnType<typeof dlopen<typeof flockSignature>> | undefined;

function loadFlock() {
  if (process.platform === "darwin") return dlopen("/usr/lib/libSystem.B.dylib", flockSignature);
  try {
    return dlopen("libc.so.6", flockSignature);
  } catch {
    return dlopen("libc.so", flockSignature);
  }
}

export function tryLock(path: string) {
  lockLibrary ??= loadFlock();
  const fd = openPrivateFile(path, constants.O_RDONLY | constants.O_CREAT);
  // LOCK_EX | LOCK_NB. The kernel releases it even when the owner is killed.
  if (lockLibrary.symbols.flock(fd, 6) === 0) return () => closeSync(fd);
  closeSync(fd);
}

export async function acquireLock(path: string, deadline: number, failure: string) {
  for (;;) {
    const release = tryLock(path);
    if (release) return release;
    if (performance.now() >= deadline) throw new Error(failure);
    await Bun.sleep(40);
  }
}
