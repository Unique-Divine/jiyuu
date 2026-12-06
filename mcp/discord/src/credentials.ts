import { homedir } from "node:os";
import { join } from "node:path";
import { storeCommand } from "./encrypt-secrets.js";
import { createSetupPrompts } from "./setup-prompts.js";

const entry = "discord-token";

function directory(): string {
  return join(process.env.BOKU_HOME || join(homedir(), ".boku"), "discord-mcp", "secrets");
}

export function readDiscordToken(): string | undefined {
  const bytes = storeCommand("get", directory(), entry);
  if (!bytes) return;
  try {
    const token = bytes.toString("utf8");
    if (!token || /\s|\0/.test(token)) throw new Error("Invalid encrypted Discord token");
    return token;
  } finally {
    bytes.fill(0);
  }
}

export async function setupDiscordCredentials(): Promise<void> {
  const prompt = createSetupPrompts();
  let token: string;
  try {
    token = (await prompt.secret("Discord bot token: ")).trim();
  } finally {
    prompt.close();
  }
  if (!token || /\s|\0/.test(token)) throw new Error("Enter a Discord bot token");
  let verified = false;
  try {
    const response = await fetch("https://discord.com/api/v10/users/@me", {
      headers: { Authorization: `Bot ${token}` },
      redirect: "error",
      signal: AbortSignal.timeout(10000),
    });
    const identity: unknown = response.ok ? await response.json() : null;
    verified = !!identity && typeof identity === "object" &&
      "bot" in identity && identity.bot === true;
  } catch {
    throw new Error("Unable to verify the Discord bot token");
  }
  if (!verified) throw new Error("Discord did not accept the bot token");
  const bytes = Buffer.from(token);
  try {
    storeCommand("put", directory(), entry, bytes);
  } finally {
    bytes.fill(0);
  }
  console.log("Saved the encrypted Discord bot profile");
}
