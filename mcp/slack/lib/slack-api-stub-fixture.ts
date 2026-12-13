import { saveTokens } from "./encrypted-credentials.ts"
import { fixtureCredentialStore } from "./credential-store-fixture.ts"

export const PLACEHOLDER_TOKEN = "xoxc-test-placeholder"
export const PLACEHOLDER_COOKIE = "xoxd-test-placeholder"

type Params = Record<string, unknown>;
type SlackResponse = object | Response;
type StubResponse = SlackResponse | ((params: Params) => SlackResponse);

export function stubSlackApi(responses: Record<string, StubResponse>, upload?: { url: string; target: URL }) {
  const originalFetch = globalThis.fetch
  const restoreStore = fixtureCredentialStore()
  const calls: { method: string; params: Params }[] = [];
  const wireCalls: { method: string; contentType: string; body: string }[] = [];

  saveTokens(PLACEHOLDER_TOKEN, PLACEHOLDER_COOKIE)

  const mockFetch = async (url: string | URL | Request, init: RequestInit = {}) => {
    if (upload && String(url) === upload.url) return originalFetch(upload.target, init);
    const method = String(url).replace("https://slack.com/api/", "")
    const params = parseBody(init)
    calls.push({ method, params });
    wireCalls.push({ method, contentType: new Headers(init.headers).get("Content-Type") ?? "", body: String(init.body ?? "") });
    const entry = responses[method]
    if (entry === undefined) {
      throw new Error(`slack-api-stub: no response for ${method}`)
    }
    const body = typeof entry === "function" ? entry(params) : entry
    if (body instanceof Response) return body;
    return new Response(JSON.stringify(body), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    })
  }

  globalThis.fetch = Object.assign(mockFetch, { preconnect: originalFetch.preconnect });

  return {
    calls,
    wireCalls,
    setToken(token: string) { saveTokens(token, PLACEHOLDER_COOKIE) },
    restore() {
      globalThis.fetch = originalFetch
      restoreStore()
    },
  }
}

function parseBody(init: RequestInit): Params {
  const contentType = new Headers(init.headers).get("Content-Type") ?? ""
  if (contentType.startsWith("application/json")) {
    return JSON.parse(String(init.body ?? "{}"))
  }
  return Object.fromEntries(new URLSearchParams(String(init.body ?? "")))
}
