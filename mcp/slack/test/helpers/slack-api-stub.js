import { saveTokens } from "../../lib/encrypted-credentials.ts"
import { fixtureCredentialStore } from "./credential-store.ts"

export const PLACEHOLDER_TOKEN = "xoxc-test-placeholder"
export const PLACEHOLDER_COOKIE = "xoxd-test-placeholder"

/**
 * @param {Record<string, object | ((params: object) => object)>} responses
 *   Slack method name to response body, or to a function of the request
 *   params that returns the body.
 */
export function stubSlackApi(responses) {
  const originalFetch = globalThis.fetch
  const restoreStore = fixtureCredentialStore()
  const calls = []

  saveTokens(PLACEHOLDER_TOKEN, PLACEHOLDER_COOKIE)

  globalThis.fetch = async (url, init = {}) => {
    const method = String(url).replace("https://slack.com/api/", "")
    const params = parseBody(init)
    calls.push({ method, params })
    const entry = responses[method]
    if (entry === undefined) {
      throw new Error(`slack-api-stub: no response for ${method}`)
    }
    const body = typeof entry === "function" ? entry(params) : entry
    return new Response(JSON.stringify(body), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    })
  }

  return {
    calls,
    setToken(token) {
      saveTokens(token, PLACEHOLDER_COOKIE)
    },
    restore() {
      globalThis.fetch = originalFetch
      restoreStore()
    },
  }
}

function parseBody(init) {
  const contentType = init.headers?.["Content-Type"] || ""
  if (contentType.startsWith("application/json")) {
    return JSON.parse(init.body || "{}")
  }
  return Object.fromEntries(new URLSearchParams(init.body || ""))
}
