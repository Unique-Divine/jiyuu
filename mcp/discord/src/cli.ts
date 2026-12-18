import { join } from "node:path"
import { unlinkSync } from "node:fs"
import { acquireLock, serviceDirectory, servicePaths, socketListening, socketMetadata, serviceStatus } from "./service-paths.js"
import { HelperUnavailableError } from "./encrypt-secrets-helper.js"
import { isLoopbackHost, resolveHttpHost } from "./httpHost.js"
import { error, info } from "./logger.js"

export async function runDiscordMcp({ legacyApp = false } = {}) {
  const args = process.argv.slice(2)
  function option(name: string): string | undefined {
    const index = args.indexOf(name)
    return index === -1 ? undefined : args[index + 1]
  }

  if (args.includes("--help")) {
    console.log(`Usage: mcp-discord [command or options]
  (default), --transport stdio   Connect to the shared daemon
  serve                          Run the private Unix socket daemon
  --standalone                   Run a per-client stdio server
  --transport http --shared      Share a loopback HTTP and Unix socket server
  --transport http               Run an explicit hosted HTTP server
  --setup                        Enroll an encrypted Discord bot profile
  --doctor                       Check profile and daemon health`)
    return
  }
  if (args.includes("--setup")) {
    try {
      await (await import("./credentials.js")).setupDiscordCredentials()
    } catch (cause) {
      error(cause instanceof Error ? cause.message : "Discord setup failed")
      process.exitCode = 1
    }
    return
  }
  const inlineConfig = args
    .find((arg) => arg.startsWith("--config="))
    ?.slice("--config=".length)
  const config = inlineConfig ?? option("--config")
  const doctor = args.includes("--doctor")
  if (
    args.includes("--config") &&
    (config === undefined || config.startsWith("--"))
  ) {
    error("Legacy Discord --config has no bot token")
    process.exitCode = 1
    return
  }
  const transportName = (option("--transport") ?? "stdio").toLowerCase()
  const privateDaemon = args[0] === "serve"
  const shared = privateDaemon || args.includes("--shared")
  if (!legacyApp && !doctor && !shared && transportName === "stdio" && !args.includes("--standalone")) {
    try {
      await (await import("./stdio-bridge.js")).runBridge(config)
    } catch (cause) {
      error(cause instanceof Error ? cause.message : "Discord MCP relay failed")
      process.exitCode = 1
    }
    return
  }
  if (!["http", "stdio"].includes(transportName)) {
    error("Unknown Discord MCP transport. Use stdio or http.")
    process.exit(1)
  }
  if (shared && !privateDaemon && transportName !== "http") {
    error("--shared requires --transport http")
    process.exit(1)
  }

  const host = privateDaemon ? "127.0.0.1" : resolveHttpHost(args, process.env)
  if (shared && (config !== undefined || !isLoopbackHost(host))) {
    error(
      "Shared HTTP requires an encrypted Discord profile and a loopback host. Run --setup.",
    )
    process.exit(1)
  }

  const paths = shared || doctor ? servicePaths() : undefined
  if (shared && paths) {
    serviceDirectory(paths.run)
    if (!process.env.INVOCATION_ID && await (await import("./service-launch.js")).managedService(paths)) {
      error("Discord MCP already has a managed user service. Start it with systemctl --user start mcp-discord.service.")
      process.exit(1)
    }
    await acquireLock(join(paths.run, "serve.lock"), performance.now(), "Discord MCP daemon is already running or starting")
    if (await socketListening(paths.socket)) throw new Error("Discord MCP daemon already listening")
    if (socketMetadata(paths.socket)) unlinkSync(paths.socket)
  }
  const { importDiscordToken, legacyDiscordToken, readDiscordToken, verifyDiscordToken } = await import("./credentials.js")
  let token: string | undefined
  try {
    token = readDiscordToken()
    if (doctor) {
      if (!token) {
        const sources = [
          config !== undefined ? "--config" : undefined,
          process.env.DISCORD_TOKEN ? "launch environment" : undefined,
        ].filter(Boolean)
        info("Helper available. Encrypted Discord profile missing.")
        info(
          sources.length
            ? `Legacy sources: ${sources.join(", ")}. Launch Discord MCP to migrate the login.`
            : "Run mcp-discord --setup to enroll a Discord bot.",
        )
        process.exitCode = 1
        return
      }
      await verifyDiscordToken(token)
      info("Helper available. Encrypted Discord bot profile authenticated.")
      if (!paths) return
      serviceDirectory(paths.run)
      const status = await serviceStatus(paths, performance.now() + 1000)
      info(status ? JSON.stringify(status) : "Discord MCP daemon is not running")
      return
    }
  } catch (cause) {
    error(
      cause instanceof HelperUnavailableError ||
        (doctor && cause instanceof Error)
        ? cause.message
        : "Could not load the encrypted Discord profile. Check encrypt-secrets and run --setup.",
    )
    process.exit(1)
  }
  try {
    const legacy = legacyDiscordToken(config)
    if (token && legacy && token !== legacy) throw new Error("Encrypted Discord profile differs from the legacy bot token")
    if (!token) {
      if (legacy) {
        await importDiscordToken(legacy)
        token = readDiscordToken()
        info("Migrated the existing Discord login into the encrypted profile.")
      }
    }
  } catch (cause) {
    error(
      cause instanceof Error
        ? cause.message
        : "Discord credential migration failed",
    )
    process.exit(1)
  }
  const requestedPort = Number.parseInt(option("--port") ?? "8080", 10)
  const port = legacyApp && !shared ? requestedPort || 8080 : requestedPort
  if (shared && (!token?.trim() || !isLoopbackHost(host))) {
    error(
      "Shared mode requires an encrypted Discord profile and a loopback host. Run mcp-discord --setup.",
    )
    process.exit(1)
  }
  if (
    transportName === "http" &&
    (!Number.isInteger(port) || port < 1 || port > 65535)
  ) {
    error("HTTP port must be between 1 and 65535")
    process.exit(1)
  }

  const { Client, GatewayIntentBits } = await import("discord.js")
  const { DiscordMCPServer, isDiscordReady } = await import("./server.js")
  const { StdioTransport, StreamableHttpTransport } = await import("./transport.js")
  const client = new Client({
    intents: [
      GatewayIntentBits.Guilds,
      GatewayIntentBits.GuildMessages,
      GatewayIntentBits.MessageContent,
      ...(legacyApp ? [] : [GatewayIntentBits.GuildMembers]),
    ],
  })
  const isHttp = privateDaemon || transportName === "http"
  const transport: import("./transport.js").MCPTransport = isHttp
    ? new StreamableHttpTransport({
        port,
        socket: shared ? paths?.socket : undefined,
        privateOnly: privateDaemon,
        lifecycle: shared ? { active: () => mcpServer.activeCalls, shutdown: () => void shutdown("upgrade") } : undefined,
        host,
        isReady: shared ? () => isDiscordReady(client) : undefined,
      })
    : new StdioTransport()
  const mcpServer: import("./server.js").DiscordMCPServer = new DiscordMCPServer(client, transport, undefined, shared, () => transport instanceof StreamableHttpTransport && transport.draining)

  let shuttingDown = false
  async function shutdown(reason: string, exitCode = 0) {
    if (shuttingDown) return
    shuttingDown = true
    info(`Shutting down (${reason})`)
    const force = setTimeout(() => process.exit(exitCode), 3000)
    force.unref()
    try {
      await mcpServer.stop()
    } catch {
      error("Could not stop the MCP server")
    }
    process.exit(exitCode)
  }

  process.on("SIGINT", () => void shutdown("SIGINT"))
  process.on("SIGTERM", () => void shutdown("SIGTERM"))
  if (!isHttp) {
    process.stdin.on("close", () => void shutdown("stdin close"))
    process.stdin.on("end", () => void shutdown("stdin end"))
  }

  async function login() {
    if (!token) {
      info("No encrypted Discord profile. Run the local CLI with --setup.")
      return
    }
    client.token = token
    try {
      await client.login(token)
      info("Successfully logged in to Discord")
    } catch (err) {
      if (
        err instanceof Error &&
        err.message.includes(
          "Privileged intent provided is not enabled or whitelisted",
        )
      ) {
        error(
          "Login failed: Enable the required privileged intents in the Discord Developer Portal.",
        )
      } else {
        error("Could not log in to Discord")
      }
      if (shared) await shutdown("Discord login failed", 1)
    }
  }

  try {
    // Shared readiness probes and legacy app clients can connect while Discord logs in.
    const loginBeforeStart = !shared && !legacyApp
    if (loginBeforeStart) await login()
    await mcpServer.start()
    info("MCP server started successfully")
    if (!loginBeforeStart) await login()
  } catch (err) {
    // Node system error codes identify bind failures without including credentials.
    const code = (err as NodeJS.ErrnoException)?.code
    error(
      typeof code === "string" && /^E[A-Z0-9_]+$/.test(code)
        ? `Could not start the MCP server (${code})`
        : "Could not start the MCP server",
    )
    await shutdown("startup failed", 1)
  }
}
