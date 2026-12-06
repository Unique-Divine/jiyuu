import { Client } from "discord.js"
import { readDiscordToken } from "../credentials.js"
import { error, info } from "../logger.js"
import { DiscordLoginSchema } from "../schemas.js"
import { ToolHandler } from "./types.js"

// Create a function to properly wait for client to be ready
async function waitForReady(
  client: Client,
  token: string,
  timeoutMs = 30000,
): Promise<Client> {
  return new Promise((resolve, reject) => {
    // Set a timeout to prevent hanging if ready event never fires
    const timeout = setTimeout(() => {
      reject(new Error(`Client ready event timed out after ${timeoutMs}ms`))
    }, timeoutMs)

    // If client is already ready, resolve immediately
    if (client.isReady()) {
      clearTimeout(timeout)
      resolve(client)
      return
    }

    // Listen for ready event
    const readyHandler = () => {
      info("Client ready event received")
      clearTimeout(timeout)
      resolve(client)
    }

    // Listen for error event
    const errorHandler = (err: Error) => {
      clearTimeout(timeout)
      client.removeListener("ready", readyHandler)
      reject(err)
    }

    // Attach listeners
    client.once("ready", readyHandler)
    client.once("error", errorHandler)

    // Start login process
    info("Starting login process and waiting for ready event")
    client.login(token).catch((err: Error) => {
      clearTimeout(timeout)
      client.removeListener("ready", readyHandler)
      client.removeListener("error", errorHandler)
      reject(err)
    })
  })
}

export const loginHandler: ToolHandler = async (args, context) => {
  if (!DiscordLoginSchema.safeParse(args ?? {}).success) {
    return {
      content: [
        {
          type: "text",
          text: "Run --setup locally to change Discord credentials.",
        },
      ],
      isError: true,
    }
  }
  try {
    if (context.client.isReady()) {
      return {
        content: [
          {
            type: "text",
            text: `Already logged in as: ${context.client.user?.tag}`,
          },
        ],
      }
    }
    const token = readDiscordToken()
    if (!token) {
      return {
        content: [
          {
            type: "text",
            text: "Run --setup locally to save the Discord bot token.",
          },
        ],
        isError: true,
      }
    }
    context.client = await waitForReady(context.client, token)
    return {
      content: [
        {
          type: "text",
          text: `Successfully logged in to Discord: ${context.client.user?.tag}`,
        },
      ],
    }
  } catch {
    error("Could not connect using the encrypted Discord bot profile")
    return {
      content: [
        {
          type: "text",
          text: "Discord login failed. Check the local encrypted profile.",
        },
      ],
      isError: true,
    }
  }
}
