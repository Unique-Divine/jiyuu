/**
 * Slack API Client
 *
 * Handles all Slack API communication with:
 * - Automatic token refresh on auth failure
 * - User name caching with LRU + TTL
 * - Rate limiting
 * - Network error retry with exponential backoff
 * - Proactive token health checking
 */

import { platform as osPlatform } from "node:os"
import {
  extractFromChrome,
  getLastExtractionError,
  isAutoRefreshAvailable,
  loadTokensReadOnly,
  saveAutoHealTelemetry,
  saveVerifiedTokens,
} from "./token-store.js"

// ============ Configuration ============

const TOKEN_WARNING_AGE = 10 * 24 * 60 * 60 * 1000 // 10 days
const TOKEN_CRITICAL_AGE = 13 * 24 * 60 * 60 * 1000 // 13 days
const STUCK_THRESHOLD_MS = 24 * 60 * 60 * 1000 // Escalate to 'stuck' after 24h of repeated auto-heal failures
const REFRESH_COOLDOWN = 60 * 60 * 1000 // 1 hour between refresh attempts
const USER_CACHE_MAX_SIZE = 500
const USER_CACHE_TTL = 60 * 60 * 1000 // 1 hour

const RETRYABLE_NETWORK_ERRORS = [
  "ECONNRESET",
  "ETIMEDOUT",
  "ENOTFOUND",
  "EAI_AGAIN",
  "ECONNREFUSED",
  "EPIPE",
  "UND_ERR_CONNECT_TIMEOUT",
]

// Slack API methods that require form-encoded params instead of JSON
const FORM_ENCODED_METHODS = new Set([
  "activity.feed",
  "activity.archive",
  "activity.markRead",
  "activity.markUnread",
  "messages.list",
  "conversations.replies",
  "search.messages",
  "search.all",
  "search.files",
  "users.info",
])

let lastRefreshAttempt = 0

// ============ LRU Cache with TTL ============

class LRUCache {
  constructor(maxSize = 500, ttlMs = 60 * 60 * 1000) {
    this.maxSize = maxSize
    this.ttlMs = ttlMs
    this.cache = new Map()
  }

  get(key) {
    const entry = this.cache.get(key)
    if (!entry) return null
    if (Date.now() > entry.expiry) {
      this.cache.delete(key)
      return null
    }
    // Move to end (most recently used)
    this.cache.delete(key)
    this.cache.set(key, entry)
    return entry.value
  }

  set(key, value) {
    // Delete if exists (to update position)
    this.cache.delete(key)
    // Evict oldest if at capacity
    if (this.cache.size >= this.maxSize) {
      const firstKey = this.cache.keys().next().value
      this.cache.delete(firstKey)
    }
    this.cache.set(key, {
      value,
      expiry: Date.now() + this.ttlMs,
    })
  }

  has(key) {
    return this.get(key) !== null
  }

  get size() {
    return this.cache.size
  }

  clear() {
    this.cache.clear()
  }

  stats() {
    return { size: this.cache.size, maxSize: this.maxSize, ttlMs: this.ttlMs }
  }
}

// User cache with LRU + TTL
const userCache = new LRUCache(USER_CACHE_MAX_SIZE, USER_CACHE_TTL)

// ============ Token Health ============

/**
 * How to refresh the session token by hand, for platforms where Chrome
 * auto-heal can't run.
 */
export function manualRefreshAdvice(platformName = osPlatform()) {
  return `Auto-refresh only runs on macOS, not ${platformName}. To refresh by hand, sign in to Slack in your browser, then run bunx @uniquedivine/mcp-slack --setup.`
}

async function refreshFromChrome(
  extract = extractFromChrome,
  persist = saveVerifiedTokens,
) {
  try {
    const tokens = extract()
    if (tokens) {
      await persist(tokens.token, tokens.cookie)
      return null
    }
    return (
      getLastExtractionError() ?? {
        code: "chrome_extraction_failed",
        message: "Chrome extraction did not return credentials.",
      }
    )
  } catch {
    return {
      code: "credential_refresh_failed",
      message: "Could not verify or save the refreshed Slack credentials.",
    }
  }
}

/**
 * Check token health and attempt proactive refresh if needed.
 *
 * Options (for tests): autoHealAvailable defaults to isAutoRefreshAvailable(),
 * platformName to os.platform(), and creds to the stored credentials. Where auto-heal can't run, the check
 * skips the Chrome refresh, never reports auto-heal as failing or stuck, and
 * gives manual-refresh advice with the token-age warning.
 */
export async function checkTokenHealth(logger = console, options = {}) {
  const {
    autoHealAvailable = isAutoRefreshAvailable(),
    platformName = osPlatform(),
    creds: injectedCreds,
  } = options
  const creds = injectedCreds ?? loadTokensReadOnly({ telemetry: true })

  if (!creds) {
    return {
      healthy: false,
      reason: "no_tokens",
      age_known: false,
      age_state: "missing",
      message: "No credentials found",
    }
  }

  const updatedAtMs = creds.updatedAt
    ? new Date(creds.updatedAt).getTime()
    : Number.NaN
  const hasKnownAge = Number.isFinite(updatedAtMs)
  const tokenAge = hasKnownAge ? Date.now() - updatedAtMs : null
  const ageHours = hasKnownAge
    ? Math.round((tokenAge / (60 * 60 * 1000)) * 10) / 10
    : null

  // Read auto-heal telemetry (populated when credential health has been checked). Where
  // auto-heal can't run, older telemetry such as unsupported_platform isn't
  // a failure, so it's ignored.
  let lastAutoHealAttempt = autoHealAvailable
    ? creds.lastAutoHealAttempt || null
    : null
  let lastAutoHealError = autoHealAvailable
    ? creds.lastAutoHealError || null
    : null
  let stuckSince = autoHealAvailable ? creds.stuckSince || null : null

  // Attempt proactive refresh if token is getting old
  if (
    autoHealAvailable &&
    hasKnownAge &&
    tokenAge > TOKEN_WARNING_AGE &&
    Date.now() - lastRefreshAttempt > REFRESH_COOLDOWN
  ) {
    lastRefreshAttempt = Date.now()
    const attemptAt = new Date().toISOString()
    logger.error?.(`Token is ${ageHours}h old, attempting proactive refresh...`)

    const extractionError = await refreshFromChrome(
      options.extractTokens,
      options.persistTokens,
    )
    if (!extractionError) {
      saveAutoHealTelemetry({ attemptAt, error: null })
      logger.error?.("Proactively refreshed tokens from Chrome")
      return {
        healthy: true,
        refreshed: true,
        age_hours: 0,
        age_known: true,
        age_state: "fresh",
        source: "chrome-auto",
        last_auto_heal_attempt: attemptAt,
        last_auto_heal_error: null,
        stuck_since: null,
        message: "Tokens refreshed successfully",
      }
    } else {
      const errorCode = extractionError.code
      saveAutoHealTelemetry({ attemptAt, error: errorCode })
      lastAutoHealAttempt = attemptAt
      if (lastAutoHealError !== errorCode) {
        stuckSince = attemptAt
      }
      lastAutoHealError = errorCode
      logger.error?.(
        `Could not refresh from Chrome: ${extractionError?.message || "unknown error"}`,
      )
    }
  }

  const stuckSinceMs = stuckSince ? new Date(stuckSince).getTime() : Number.NaN
  const isStuck =
    autoHealAvailable &&
    Number.isFinite(stuckSinceMs) &&
    Date.now() - stuckSinceMs > STUCK_THRESHOLD_MS &&
    !!lastAutoHealError

  return {
    healthy: !hasKnownAge || tokenAge < TOKEN_CRITICAL_AGE,
    age_hours: ageHours,
    age_known: hasKnownAge,
    age_state: isStuck
      ? "stuck"
      : !hasKnownAge
        ? "unknown"
        : tokenAge > TOKEN_CRITICAL_AGE
          ? "critical"
          : tokenAge > TOKEN_WARNING_AGE
            ? "warning"
            : "healthy",
    warning: hasKnownAge && tokenAge > TOKEN_WARNING_AGE,
    critical: hasKnownAge && tokenAge > TOKEN_CRITICAL_AGE,
    stuck: isStuck,
    source: creds.source,
    updated_at: creds.updatedAt,
    last_auto_heal_attempt: lastAutoHealAttempt,
    last_auto_heal_error: lastAutoHealError,
    stuck_since: stuckSince,
    auto_heal_available: autoHealAvailable,
    message: isStuck
      ? `Auto-heal has been failing since ${stuckSince} (last error: ${lastAutoHealError}). Open Chrome > View > Developer > Allow JavaScript from Apple Events, then run npm run tokens:auto.`
      : !hasKnownAge
        ? "Token age unknown (missing timestamp) - auth can still be valid"
        : tokenAge > TOKEN_CRITICAL_AGE
          ? autoHealAvailable
            ? "Token may expire soon - open Slack in Chrome"
            : `Token may expire soon. ${manualRefreshAdvice(platformName)}`
          : tokenAge > TOKEN_WARNING_AGE
            ? autoHealAvailable
              ? "Token is getting old - will auto-refresh if Slack tab is open"
              : `Token is getting old. ${manualRefreshAdvice(platformName)}`
            : "Token is healthy",
  }
}

/**
 * Make an authenticated Slack API call
 * Features: auth retry, rate limit handling, network error retry
 *
 * Option `expectedToken` pins the call to one session: every attempt,
 * retries included, throws Error("session_changed") without sending when
 * the loaded token differs.
 */
export async function slackAPI(method, params = {}, options = {}) {
  const {
    retryOnAuthFail = true,
    retryCount = 0,
    maxRetries = 3,
    logger = console,
    expectedToken,
    allowAutoRefresh = true,
  } = options

  const creds = loadTokensReadOnly()
  if (!creds) {
    throw new Error(
      "No credentials available. Run bunx @uniquedivine/mcp-slack --setup or open Slack in Chrome.",
    )
  }
  if (expectedToken !== undefined && creds.token !== expectedToken) {
    const err = new Error("session_changed")
    err.code = "session_changed"
    throw err
  }

  // Proactive token health check (non-blocking, only on first attempt)
  if (allowAutoRefresh && retryCount === 0) {
    checkTokenHealth({ error: () => {} }).catch(() => {})
  }

  const useForm = FORM_ENCODED_METHODS.has(method)

  let response
  try {
    const headers = {
      Authorization: `Bearer ${creds.token}`,
      Cookie: `d=${creds.cookie}`,
    }

    let body
    if (useForm) {
      // URLSearchParams coerces non-primitives to "[object Object]",
      // so stringify any arrays/objects before encoding.
      const safeParams = {}
      for (const [key, value] of Object.entries(params)) {
        if (value === undefined || value === null) continue
        safeParams[key] =
          typeof value === "object" ? JSON.stringify(value) : String(value)
      }
      headers["Content-Type"] =
        "application/x-www-form-urlencoded; charset=utf-8"
      body = new URLSearchParams(safeParams).toString()
    } else {
      headers["Content-Type"] = "application/json; charset=utf-8"
      body = JSON.stringify(params)
    }

    response = await fetch(`https://slack.com/api/${method}`, {
      method: "POST",
      headers,
      body,
    })
  } catch (networkError) {
    // Retry on network errors with exponential backoff + jitter
    if (retryCount < maxRetries) {
      const isRetryable = RETRYABLE_NETWORK_ERRORS.some(
        (e) =>
          networkError.message?.includes(e) ||
          networkError.code === e ||
          networkError.cause?.code === e,
      )
      if (isRetryable || networkError.message?.includes("fetch")) {
        const backoff = Math.min(1000 * Math.pow(2, retryCount), 10000)
        const jitter = Math.random() * 1000
        logger.error?.(
          `Network error on ${method}: ${networkError.message}, retry ${retryCount + 1}/${maxRetries} in ${Math.round(backoff + jitter)}ms`,
        )
        await sleep(backoff + jitter)
        return slackAPI(method, params, {
          ...options,
          retryCount: retryCount + 1,
        })
      }
    }
    throw networkError
  }

  let data
  try {
    data = await response.json()
  } catch (parseError) {
    throw new Error(
      `Slack API ${method} returned non-JSON (HTTP ${response.status}): ${parseError.message}`,
    )
  }

  if (!data.ok) {
    // Handle rate limiting with exponential backoff
    if (data.error === "ratelimited" && retryCount < maxRetries) {
      const retryAfter = parseInt(
        response.headers.get("Retry-After") || "5",
        10,
      )
      const backoff = Math.min(retryAfter * 1000, 30000) * (retryCount + 1)
      const jitter = Math.random() * 1000
      logger.error?.(
        `Rate limited on ${method}, waiting ${Math.round(backoff + jitter)}ms before retry ${retryCount + 1}/${maxRetries}`,
      )
      await sleep(backoff + jitter)
      return slackAPI(method, params, {
        ...options,
        retryCount: retryCount + 1,
      })
    }

    // Handle auth errors with auto-retry
    if (
      (data.error === "invalid_auth" || data.error === "token_expired") &&
      allowAutoRefresh &&
      retryOnAuthFail &&
      !isAutoRefreshAvailable()
    ) {
      // Chrome auto-heal can't run here, so don't try it or record it as a
      // failure; point to the manual refresh instead.
      const err = new Error(
        `Slack auth failed (${data.error}). ${manualRefreshAdvice()}`,
      )
      err.code = "token_auth_failed"
      err.slack_error = data.error
      err.extraction_error = {
        code: "unsupported_platform",
        message: "Chrome auto-extraction is only available on macOS.",
        detail: null,
      }
      err.next_action = manualRefreshAdvice()
      throw err
    }
    if (
      (data.error === "invalid_auth" || data.error === "token_expired") &&
      allowAutoRefresh &&
      retryOnAuthFail
    ) {
      logger.error?.("Token expired, attempting Chrome auto-extraction...")
      const attemptAt = new Date().toISOString()
      const extractionError = await refreshFromChrome()
      if (!extractionError) {
        saveAutoHealTelemetry({ attemptAt, error: null })
        // Retry the request
        return slackAPI(method, params, { ...options, retryOnAuthFail: false })
      }
      saveAutoHealTelemetry({ attemptAt, error: extractionError.code })
      const err = new Error(
        `Slack auth failed (${data.error}) and auto-heal could not refresh tokens: ${extractionError.message}`,
      )
      err.code = "token_auth_failed"
      err.slack_error = data.error
      err.extraction_error = extractionError
      err.next_action =
        "Open http://localhost:3000 and click Refresh, OR run `npm run tokens:auto` with Slack open in Chrome, OR check Chrome > View > Developer > Allow JavaScript from Apple Events."
      throw err
    }
    throw new Error(data.error || "Slack API error")
  }

  return data
}

/**
 * Resolve user ID to real name (with LRU caching)
 */
export async function resolveUser(userId, options = {}) {
  if (!userId) return "unknown"

  const cached = userCache.get(userId)
  if (cached) return cached

  try {
    const result = await slackAPI("users.info", { user: userId }, options)
    const name = result.user?.real_name || result.user?.name || userId
    userCache.set(userId, name)
    return name
  } catch (e) {
    // Cache the ID itself to avoid repeated failed lookups
    userCache.set(userId, userId)
    return userId
  }
}

/**
 * Clear the user cache
 */
export function clearUserCache() {
  userCache.clear()
}

/**
 * Get user cache stats
 */
export function getUserCacheStats() {
  return userCache.stats()
}

/**
 * Format a Slack timestamp to ISO string
 */
export function formatTimestamp(ts) {
  const parsed = parseFloat(ts)
  if (!Number.isFinite(parsed)) return null
  return new Date(parsed * 1000).toISOString()
}

/**
 * Convert ISO date to Slack timestamp
 */
export function toSlackTimestamp(isoDate) {
  return (new Date(isoDate).getTime() / 1000).toString()
}

/**
 * Sleep for rate limiting
 */
export function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms))
}
