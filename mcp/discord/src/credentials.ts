import { homedir } from "node:os"
import { join } from "node:path"
import { storeCommand } from "./encrypt-secrets.js"
import { createSetupPrompts } from "./setup-prompts.js"

const entry = "discord-token"

function directory(): string {
  return join(
    process.env.BOKU_HOME || join(homedir(), ".boku"),
    "discord-mcp",
    "secrets",
  )
}

export function readDiscordToken(): string | undefined {
  const bytes = storeCommand("get", directory(), entry)
  if (!bytes) return
  try {
    const token = bytes.toString("utf8")
    if (!token || /\s|\0/.test(token))
      throw new Error("Invalid encrypted Discord token")
    return token
  } finally {
    bytes.fill(0)
  }
}

export async function setupDiscordCredentials(): Promise<void> {
  const prompt = createSetupPrompts()
  let token: string
  try {
    token = (await prompt.secret("Discord bot token: ")).trim()
  } finally {
    prompt.close()
  }
  await verifyDiscordToken(token)
  const bytes = Buffer.from(token)
  try {
    storeCommand("put", directory(), entry, bytes)
  } finally {
    bytes.fill(0)
  }
  console.log("Saved the encrypted Discord bot profile")
}

type AuthFetch = (url: string, init: RequestInit) => Promise<Response>

export async function verifyDiscordToken(
  token: string,
  request: AuthFetch = fetch,
): Promise<void> {
  if (!token || /\s|\0/.test(token))
    throw new Error("Enter a Discord bot token")
  let verified = false
  try {
    const response = await request("https://discord.com/api/v10/users/@me", {
      headers: { Authorization: `Bot ${token}` },
      redirect: "error",
      signal: AbortSignal.timeout(10000),
    })
    const identity: unknown = response.ok ? await response.json() : null
    verified =
      !!identity &&
      typeof identity === "object" &&
      "bot" in identity &&
      identity.bot === true
  } catch {
    throw new Error("Unable to verify the Discord bot token")
  }
  if (!verified) throw new Error("Discord did not accept the bot token")
}

export async function importDiscordToken(
  token: string,
  request?: AuthFetch,
): Promise<void> {
  await verifyDiscordToken(token, request)
  const bytes = Buffer.from(token)
  try {
    storeCommand("create", directory(), entry, bytes)
  } finally {
    bytes.fill(0)
  }
  if (readDiscordToken() !== token) {
    throw new Error(
      "Encrypted Discord profile differs from the legacy bot token",
    )
  }
}

export function legacyDiscordToken(
  config: string | undefined,
): string | undefined {
  const inherited = process.env.DISCORD_TOKEN?.trim()
  let argument = config?.trim()
  if (argument?.startsWith("{")) {
    try {
      const parsed: unknown = JSON.parse(argument)
      if (
        !parsed ||
        typeof parsed !== "object" ||
        !("DISCORD_TOKEN" in parsed) ||
        typeof parsed.DISCORD_TOKEN !== "string"
      )
        throw new Error()
      argument = parsed.DISCORD_TOKEN.trim()
    } catch {
      throw new Error("Legacy Discord --config does not contain a bot token")
    }
  }
  if (config !== undefined && !argument)
    throw new Error("Legacy Discord --config has no bot token")
  if (inherited && argument && inherited !== argument) {
    throw new Error(
      "Legacy Discord sources disagree. Select the bot token you want to migrate.",
    )
  }
  return argument ?? inherited
}
