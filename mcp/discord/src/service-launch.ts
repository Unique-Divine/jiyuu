import { closeSync, constants, existsSync, readFileSync } from "node:fs"
import { homedir } from "node:os"
import { join, resolve } from "node:path"
import pkg from "../package.json" with { type: "json" }
const version = pkg.version
import { isNewer } from "./jiyuuMcpInfo.js"
import {
  acquireLock, CLIENT_VERSION_HEADER, openPrivateFile, READY_TIMEOUT_MS,
  serviceDirectory, servicePaths, serviceStatus, SERVICE_URL, tryLock,
} from "./service-paths.js"

type Paths = ReturnType<typeof servicePaths>

export async function prepareCredentials(paths: Paths, config?: string) {
  if (config === undefined && !process.env.DISCORD_TOKEN) return
  serviceDirectory(paths.run)
  const release = await acquireLock(join(paths.run, "start.lock"), performance.now() + READY_TIMEOUT_MS, "Discord MCP credential migration timed out")
  try {
    const { legacyDiscordToken, readDiscordToken, importDiscordToken } = await import("./credentials.js")
    const legacy = legacyDiscordToken(config)
    const existing = readDiscordToken()
    if (existing && existing !== legacy) throw new Error("Encrypted Discord profile differs from the legacy bot token")
    if (!existing && legacy) await importDiscordToken(legacy)
  } finally {
    release()
  }
}

// MCP clients often pass a minimal environment without the user bus variables.
function userSystemctl(args: string[]) {
  const runtime = process.env.XDG_RUNTIME_DIR || `/run/user/${process.getuid!()}`
  return Bun.spawn(["systemctl", "--user", ...args, "mcp-discord.service"], {
    env: {
      ...process.env,
      XDG_RUNTIME_DIR: runtime,
      DBUS_SESSION_BUS_ADDRESS: process.env.DBUS_SESSION_BUS_ADDRESS || `unix:path=${runtime}/bus`,
    },
    stdout: "ignore", stderr: "ignore", timeout: 5000,
  })
}

export async function managedService(paths: Paths) {
  if (process.platform !== "linux") return false
  const root = join(homedir(), ".boku")
  let profile = root
  try {
    profile = readFileSync(join(homedir(), ".config/mcp-discord/boku-home"), "utf8").trim()
  } catch {}
  if (resolve(profile) !== paths.home) return false
  try {
    if (await userSystemctl(["is-enabled"]).exited === 0) return true
    if (await userSystemctl(["is-active"]).exited === 0) return true
  } catch {}
  const config = process.env.XDG_CONFIG_HOME || join(homedir(), ".config")
  if (existsSync(join(config, "systemd/user/default.target.wants/mcp-discord.service"))) {
    throw new Error("Discord MCP user service is enabled but its manager is unavailable")
  }
  return false
}

export async function connectOrStart(paths: Paths, deadline: number) {
  serviceDirectory(paths.run)
  const usable = (status: Awaited<ReturnType<typeof serviceStatus>>) =>
    status?.ready && !status.draining && !isNewer(version, status.version)
  if (usable(await serviceStatus(paths, deadline))) return
  const release = await acquireLock(join(paths.run, "start.lock"), deadline, "Discord MCP startup lock timed out")
  try {
    const isManaged = await managedService(paths)
    let drainingPid: number | undefined
    let managedOwner = isManaged
    let launched = false
    let exited = false
    while (performance.now() < deadline) {
      const status = await serviceStatus(paths, deadline)
      if (usable(status)) return
      if (status?.drainTimedOut) throw new Error("Discord MCP upgrade deferred because calls are active")
      if (status?.invocationId) managedOwner = true
      if (status && isNewer(version, status.version) && status.pid !== drainingPid) {
        if (drainingPid !== undefined && managedOwner) {
          throw new Error("Discord MCP managed service restarted with an older package. Upgrade its configured package.")
        }
        const response = await fetch(SERVICE_URL + "/drain", {
          unix: paths.socket, method: "POST", redirect: "error",
          headers: { [CLIENT_VERSION_HEADER]: version }, signal: AbortSignal.timeout(1000),
        })
        if (!response.ok) throw new Error("Discord MCP could not drain the older daemon")
        drainingPid = status.pid
      }
      if (!status) {
        const free = await tryLock(join(paths.run, "serve.lock"))
        free?.()
        if (free && !launched) {
          launched = true
          if (managedOwner && !isManaged) {
            throw new Error("Discord MCP managed daemon stopped. Restart its service with the updated package.")
          }
          if (isManaged) {
            const child = userSystemctl(["start"])
            if (await child.exited !== 0) throw new Error("Discord MCP managed service could not start")
          } else {
            const fd = openPrivateFile(paths.log, constants.O_WRONLY | constants.O_APPEND | constants.O_CREAT)
            try {
              const env = { ...process.env }
              delete env.DISCORD_TOKEN
              delete env.INVOCATION_ID
              const child = Bun.spawn([process.execPath, "--no-env-file", join(import.meta.dir, "index.ts"), "serve"], {
                detached: true, env, stdio: ["ignore", fd, fd],
              })
              child.unref()
              void child.exited.then(() => { exited = true })
            } finally {
              closeSync(fd)
            }
          }
        } else if (free && exited) {
          throw new Error(`Discord MCP daemon exited. Run mcp-discord --setup or see ${paths.log}`)
        }
      }
      await Bun.sleep(40)
    }
    throw new Error(`Discord MCP startup timed out. Upgrade and restart any legacy managed HTTP service, or see ${paths.log}`)
  } finally {
    release()
  }
}
