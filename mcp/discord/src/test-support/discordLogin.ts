// Bun preload for HTTP entrypoint tests. No gateway or REST endpoints are used.
import {
  Client,
  ChannelManager,
  GatewayIntentBits,
  Status,
  type WebSocketShard,
} from "discord.js"

let fixtureClient: Client
Client.prototype.login = async function (token) {
  fixtureClient = this
  process.stderr.write("fixture login started\n")
  process.stderr.write(
    `fixture GuildMembers intent: ${this.options.intents.has(GatewayIntentBits.GuildMembers)}\n`,
  )
  if (process.env.FIXTURE_LOGIN_FAIL)
    throw Error(`fixture login rejected ${token}`)
  if (!process.env.FIXTURE_AUTO_READY) await new Promise<void>((resolve) => process.once("SIGUSR1", resolve))
  this.ws.status = Status.Ready
  const shard = { status: Status.Ready } satisfies Pick<
    WebSocketShard,
    "status"
  >
  this.ws.shards.set(0, shard as WebSocketShard)
  return token ?? ""
}
Client.prototype.destroy = async function () {
  process.stderr.write("fixture client destroyed\n")
  this.ws.status = Status.Disconnected
}
process.on("SIGUSR2", () => {
  const shard = fixtureClient.ws.shards.get(0)
  if (!shard) return
  const reconnecting = shard.status === Status.Ready
  shard.status = reconnecting ? Status.Connecting : Status.Ready
  process.stderr.write(
    `fixture ${reconnecting ? "reconnecting" : "resumed"} (client.isReady()=${fixtureClient.isReady()})\n`,
  )
})

// A synthetic write that has been dispatched but has no response yet.
if (process.env.FIXTURE_BLOCK_SEND) {
  ChannelManager.prototype.fetch = (async () => ({
    isTextBased: () => true,
    send: async () => {
      process.stderr.write("fixture send dispatched\n")
      await new Promise<void>(resolve => process.once("SIGUSR1", resolve))
      process.stderr.write("fixture send settled\n")
    },
  })) as unknown as typeof ChannelManager.prototype.fetch
}

// Simulate reaching a 30-second upgrade drain deadline without delaying the suite.
if (process.env.FIXTURE_DRAIN_CLOCK) {
  const now = Date.now.bind(Date)
  let offset = 0
  Date.now = () => now() + offset
  process.on("SIGWINCH", () => { offset += 31_000 })
}

if (process.env.FIXTURE_VERIFY_TOKEN) {
  const realFetch = globalThis.fetch
  globalThis.fetch = Object.assign(async (input: Parameters<typeof fetch>[0], init?: Parameters<typeof fetch>[1]) => {
    if (input === "https://discord.com/api/v10/users/@me") return Response.json({ bot: true })
    return realFetch(input, init)
  }, { preconnect: realFetch.preconnect }) as typeof fetch
}
