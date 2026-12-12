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

import {
  loadTokensReadOnly,
  saveVerifiedTokens,
  extractFromChrome,
  getLastExtractionError,
  saveAutoHealTelemetry,
  isAutoRefreshAvailable,
} from "./token-store.ts";
import { platform as osPlatform } from "node:os";
import { decodeSlackEnvelope, decodeSlackSuccess, isSlackObject, type SlackMethod, type SlackParams, type SlackSuccess } from "./slack-api-types.ts";

type Logger = Partial<Pick<Console, "error">>;
type TokenHealthOptions = {
  autoHealAvailable?: boolean;
  platformName?: string;
  creds?: Partial<NonNullable<ReturnType<typeof loadTokensReadOnly>>>;
  extractTokens?: typeof extractFromChrome;
  persistTokens?: typeof saveVerifiedTokens;
};

export interface SlackRequestOptions {
  retryOnAuthFail?: boolean;
  retryCount?: number;
  maxRetries?: number;
  logger?: Logger;
  expectedToken?: string;
  allowAutoRefresh?: boolean;
  verifiedAt?: number;
}

export class SlackCredentialsMissing extends Error {
  constructor() {
    super("No encrypted Slack profile is available.");
  }
}

export class SlackWriteOutcomeUnknown extends Error {}

class SlackAPIRejection extends Error {
  constructor(code: string, readonly httpStatus: number) {
    super(code);
  }
}

interface SlackAuthError extends Error {
  code: "token_auth_failed";
  slack_error: string;
  extraction_error: { code: string; message: string; detail?: string | null };
  next_action: string;
}

// ============ Configuration ============

const TOKEN_WARNING_AGE = 10 * 24 * 60 * 60 * 1000;   // 10 days
const TOKEN_CRITICAL_AGE = 13 * 24 * 60 * 60 * 1000;  // 13 days
const STUCK_THRESHOLD_MS = 24 * 60 * 60 * 1000;       // Escalate to 'stuck' after 24h of repeated auto-heal failures
const REFRESH_COOLDOWN = 60 * 60 * 1000;        // 1 hour between refresh attempts
const USER_CACHE_MAX_SIZE = 500;
const USER_CACHE_TTL = 60 * 60 * 1000;          // 1 hour

const RETRYABLE_NETWORK_ERRORS = [
  'ECONNRESET', 'ETIMEDOUT', 'ENOTFOUND', 'EAI_AGAIN',
  'ECONNREFUSED', 'EPIPE', 'UND_ERR_CONNECT_TIMEOUT'
];

// Slack API methods that require form-encoded params instead of JSON
const FORM_ENCODED_METHODS = new Set([
  "activity.feed",
  "activity.archive",
  "activity.markRead",
  "activity.markUnread",
  "messages.list",
  "conversations.replies",
  "files.getUploadURLExternal",
  "search.messages",
  "search.all",
  "search.files",
  "users.info",
]);

let lastRefreshAttempt = 0;
const retryAfterByMethod = new Map<SlackMethod, number>();
const MAX_VERIFICATION_AGE_MS = 300;

function remainingCooldown(method: SlackMethod) {
  return (retryAfterByMethod.get(method) ?? 0) - performance.now();
}

export async function waitForSlackMethod(method: SlackMethod) {
  for (let remaining = remainingCooldown(method); remaining > 0; remaining = remainingCooldown(method)) {
    await sleep(Math.min(remaining, 2_147_483_647));
  }
  retryAfterByMethod.delete(method);
}

// ============ LRU Cache with TTL ============

class LRUCache<K, V> {
  private readonly cache = new Map<K, { value: V; expiry: number }>();

  constructor(private readonly maxSize: number, private readonly ttlMs: number) {}

  get(key: K) {
    const entry = this.cache.get(key);
    if (!entry) return null;
    if (Date.now() > entry.expiry) {
      this.cache.delete(key);
      return null;
    }
    // Move to end (most recently used)
    this.cache.delete(key);
    this.cache.set(key, entry);
    return entry.value;
  }

  set(key: K, value: V) {
    // Delete if exists (to update position)
    this.cache.delete(key);
    // Evict oldest if at capacity
    if (this.cache.size >= this.maxSize) {
      const firstKey = this.cache.keys().next().value;
      if (firstKey !== undefined) this.cache.delete(firstKey);
    }
    this.cache.set(key, {
      value,
      expiry: Date.now() + this.ttlMs
    });
  }

  get size() { return this.cache.size; }

  clear() { this.cache.clear(); }

  stats() {
    return { size: this.cache.size, maxSize: this.maxSize, ttlMs: this.ttlMs };
  }
}

// User cache with LRU + TTL
const userCache = new LRUCache<string, string>(USER_CACHE_MAX_SIZE, USER_CACHE_TTL);

// ============ Token Health ============

/**
 * How to refresh the session token by hand, for platforms where Chrome
 * auto-heal can't run.
 */
export function manualRefreshAdvice(platformName: string = osPlatform()) {
  return `Auto-refresh only runs on macOS, not ${platformName}. To refresh by hand, sign in to Slack in your browser, then run bunx @uniquedivine/mcp-slack --setup.`;
}

async function refreshFromChrome(extract = extractFromChrome, persist = saveVerifiedTokens) {
  try {
    const tokens = extract();
    if (tokens) {
      await persist(tokens.token, tokens.cookie);
      return null;
    }
    return getLastExtractionError() ?? {
      code: 'chrome_extraction_failed',
      message: 'Chrome extraction did not return credentials.',
    };
  } catch {
    return {
      code: 'credential_refresh_failed',
      message: 'Could not verify or save the refreshed Slack credentials.',
    };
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
export async function checkTokenHealth(logger: Logger = console, options: TokenHealthOptions = {}) {
  const {
    autoHealAvailable = isAutoRefreshAvailable(),
    platformName = osPlatform(),
    creds: injectedCreds
  } = options;
  const creds = injectedCreds ?? loadTokensReadOnly({ telemetry: true });

  if (!creds) {
    return {
      healthy: false,
      reason: 'no_tokens',
      age_known: false,
      age_state: 'missing' as const,
      message: 'No credentials found'
    };
  }

  const updatedAtMs = creds.updatedAt ? new Date(creds.updatedAt).getTime() : Number.NaN;
  const hasKnownAge = Number.isFinite(updatedAtMs);
  const tokenAge = hasKnownAge ? Date.now() - updatedAtMs : null;
  const ageHours = tokenAge !== null
    ? Math.round(tokenAge / (60 * 60 * 1000) * 10) / 10
    : null;

  // Read auto-heal telemetry (populated when credential health has been checked). Where
  // auto-heal can't run, older telemetry such as unsupported_platform isn't
  // a failure, so it's ignored.
  let lastAutoHealAttempt = autoHealAvailable ? creds.lastAutoHealAttempt || null : null;
  let lastAutoHealError = autoHealAvailable ? creds.lastAutoHealError || null : null;
  let stuckSince = autoHealAvailable ? creds.stuckSince || null : null;

  // Attempt proactive refresh if token is getting old
  if (autoHealAvailable && tokenAge !== null && tokenAge > TOKEN_WARNING_AGE && Date.now() - lastRefreshAttempt > REFRESH_COOLDOWN) {
    lastRefreshAttempt = Date.now();
    const attemptAt = new Date().toISOString();
    logger.error?.(`Token is ${ageHours}h old, attempting proactive refresh...`);

    const extractionError = await refreshFromChrome(options.extractTokens, options.persistTokens);
    if (!extractionError) {
      saveAutoHealTelemetry({ attemptAt, error: null });
      logger.error?.('Proactively refreshed tokens from Chrome');
      return {
        healthy: true,
        refreshed: true,
        age_hours: 0,
        age_known: true,
        age_state: 'fresh' as const,
        source: 'chrome-auto',
        last_auto_heal_attempt: attemptAt,
        last_auto_heal_error: null,
        stuck_since: null,
        message: 'Tokens refreshed successfully'
      };
    } else {
      const errorCode = extractionError.code;
      saveAutoHealTelemetry({ attemptAt, error: errorCode });
      lastAutoHealAttempt = attemptAt;
      if (lastAutoHealError !== errorCode) {
        stuckSince = attemptAt;
      }
      lastAutoHealError = errorCode;
      logger.error?.(`Could not refresh from Chrome: ${extractionError?.message || 'unknown error'}`);
    }
  }

  const stuckSinceMs = stuckSince ? new Date(stuckSince).getTime() : Number.NaN;
  const isStuck = autoHealAvailable
    && Number.isFinite(stuckSinceMs)
    && (Date.now() - stuckSinceMs) > STUCK_THRESHOLD_MS
    && !!lastAutoHealError;

  return {
    healthy: tokenAge === null || tokenAge < TOKEN_CRITICAL_AGE,
    age_hours: ageHours,
    age_known: hasKnownAge,
    age_state: isStuck
      ? 'stuck'
      : tokenAge === null
        ? 'unknown'
        : tokenAge > TOKEN_CRITICAL_AGE
          ? 'critical'
          : tokenAge > TOKEN_WARNING_AGE
            ? 'warning'
            : 'healthy',
    warning: tokenAge !== null && tokenAge > TOKEN_WARNING_AGE,
    critical: tokenAge !== null && tokenAge > TOKEN_CRITICAL_AGE,
    stuck: isStuck,
    source: creds.source,
    updated_at: creds.updatedAt,
    last_auto_heal_attempt: lastAutoHealAttempt,
    last_auto_heal_error: lastAutoHealError,
    stuck_since: stuckSince,
    auto_heal_available: autoHealAvailable,
    message: isStuck
      ? `Auto-heal has been failing since ${stuckSince} (last error: ${lastAutoHealError}). Open Chrome > View > Developer > Allow JavaScript from Apple Events, then run npm run tokens:auto.`
      : tokenAge === null
        ? 'Token age unknown (missing timestamp) - auth can still be valid'
        : tokenAge > TOKEN_CRITICAL_AGE
          ? (autoHealAvailable
            ? 'Token may expire soon - open Slack in Chrome'
            : `Token may expire soon. ${manualRefreshAdvice(platformName)}`)
          : tokenAge > TOKEN_WARNING_AGE
            ? (autoHealAvailable
              ? 'Token is getting old - will auto-refresh if Slack tab is open'
              : `Token is getting old. ${manualRefreshAdvice(platformName)}`)
            : 'Token is healthy'
  };
}

/**
 * Make an authenticated Slack API call
 * Features: auth retry, rate limit handling, network error retry
 *
 * Option `expectedToken` pins the call to one session: every attempt,
 * retries included, throws Error("session_changed") without sending when
 * the loaded token differs.
 */
export async function slackAPI<M extends SlackMethod>(
  method: M, params: SlackParams<M>, options: SlackRequestOptions = {},
): Promise<SlackSuccess<M>> {
  const { retryOnAuthFail = true, retryCount = 0, logger = console, expectedToken, allowAutoRefresh = true, verifiedAt } = options;
  const guarded = verifiedAt !== undefined;
  const maxRetries = guarded ? 0 : options.maxRetries ?? 3;

  if (!guarded && remainingCooldown(method) > 0) await waitForSlackMethod(method);

  const creds = loadTokensReadOnly();
  if (!creds) {
    throw new SlackCredentialsMissing();
  }
  if (expectedToken !== undefined && creds.token !== expectedToken) {
    throw Object.assign(new Error("session_changed"), { code: "session_changed" });
  }

  // Proactive token health check (non-blocking, only on first attempt)
  if (!guarded && allowAutoRefresh && retryCount === 0) {
    checkTokenHealth({ error: () => {} }).catch(() => {});
  }

  const useForm = FORM_ENCODED_METHODS.has(method);

  let response: Response;
  try {
    const headers: Record<string, string> = {
      "Authorization": `Bearer ${creds.token}`,
      "Cookie": `d=${creds.cookie}`,
    };

    let body: string | undefined;
    if (useForm) {
      // URLSearchParams coerces non-primitives to "[object Object]",
      // so stringify any arrays/objects before encoding.
      const safeParams: Record<string, string> = {};
      for (const [key, value] of Object.entries(params)) {
        if (value === undefined || value === null) continue;
        safeParams[key] = (typeof value === "object")
          ? JSON.stringify(value)
          : String(value);
      }
      headers["Content-Type"] = "application/x-www-form-urlencoded; charset=utf-8";
      body = new URLSearchParams(safeParams).toString();
    } else {
      headers["Content-Type"] = "application/json; charset=utf-8";
      body = JSON.stringify(params);
    }

    // A cooldown can begin while a guard is reading, so check again at dispatch.
    if (guarded && (remainingCooldown(method) > 0 || performance.now() - verifiedAt > MAX_VERIFICATION_AGE_MS)) {
      throw new SlackAPIRejection("verification_expired", 409);
    }
    response = await fetch(`https://slack.com/api/${method}`, {
      method: "POST",
      headers,
      body,
    });
  } catch (networkError) {
    if (guarded && !(networkError instanceof SlackAPIRejection)) throw new SlackWriteOutcomeUnknown();
    // Retry on network errors with exponential backoff + jitter
    if (retryCount < maxRetries) {
      const message = networkError instanceof Error ? networkError.message : "";
      const cause = networkError instanceof Error ? networkError.cause : undefined;
      const isRetryable = RETRYABLE_NETWORK_ERRORS.some(e =>
        message.includes(e) ||
        (isSlackObject(networkError) && networkError.code === e) ||
        (isSlackObject(cause) && cause.code === e)
      );
      if (isRetryable || message.includes('fetch')) {
        const backoff = Math.min(1000 * Math.pow(2, retryCount), 10000);
        const jitter = Math.random() * 1000;
        logger.error?.(`Network error on ${method}: ${message}, retry ${retryCount + 1}/${maxRetries} in ${Math.round(backoff + jitter)}ms`);
        await sleep(backoff + jitter);
        return slackAPI(method, params, { ...options, retryCount: retryCount + 1 });
      }
    }
    throw networkError;
  }

  if (response.status === 429) {
    const delay = recordRateLimit(response);
    void response.body?.cancel().catch(() => {});
    if (retryCount >= maxRetries) throw new SlackAPIRejection("ratelimited", response.status);
    return retryRateLimited(delay);
  }

  let body: unknown;
  try {
    body = await response.json();
  } catch {
    throw new Error(`Slack API ${method} returned non-JSON (HTTP ${response.status})`);
  }
  const data = decodeSlackEnvelope(body);
  if (!data) throw new Error(`Slack API ${method} returned an invalid response`);

  if (!data.ok) {
    if (data.error === "ratelimited") {
      const delay = recordRateLimit(response);
      if (retryCount < maxRetries) return retryRateLimited(delay);
    }

    // Handle auth errors with auto-retry
    if ((data.error === "invalid_auth" || data.error === "token_expired") && !guarded && allowAutoRefresh && retryOnAuthFail && !isAutoRefreshAvailable()) {
      // Chrome auto-heal can't run here, so don't try it or record it as a
      // failure; point to the manual refresh instead.
      const err: SlackAuthError = Object.assign(
        new Error(`Slack auth failed (${data.error}). ${manualRefreshAdvice()}`), {
          code: "token_auth_failed" as const,
          slack_error: data.error,
          extraction_error: {
        code: 'unsupported_platform',
        message: 'Chrome auto-extraction is only available on macOS.',
            detail: null,
          },
          next_action: manualRefreshAdvice(),
        },
      );
      throw err;
    }
    if ((data.error === "invalid_auth" || data.error === "token_expired") && !guarded && allowAutoRefresh && retryOnAuthFail) {
      logger.error?.("Token expired, attempting Chrome auto-extraction...");
      const attemptAt = new Date().toISOString();
      const extractionError = await refreshFromChrome();
      if (!extractionError) {
        saveAutoHealTelemetry({ attemptAt, error: null });
        // Retry the request
        return slackAPI(method, params, { ...options, retryOnAuthFail: false });
      }
      saveAutoHealTelemetry({ attemptAt, error: extractionError.code });
      const err: SlackAuthError = Object.assign(new Error(
        `Slack auth failed (${data.error}) and auto-heal could not refresh tokens: ${extractionError.message}`
      ), {
        code: "token_auth_failed" as const,
        slack_error: data.error,
        extraction_error: extractionError,
        next_action: "Run bun run tokens:auto with Slack open in Chrome, or check Chrome > View > Developer > Allow JavaScript from Apple Events.",
      });
      throw err;
    }
    throw new SlackAPIRejection(data.error || "Slack API error", response.status);
  }

  function recordRateLimit(rateLimited: Response) {
    const value = rateLimited.headers.get("Retry-After");
    const ms = value === null ? NaN : Number(value) * 1_000;
    const delay = Number.isSafeInteger(Math.ceil(ms)) && ms >= 0 ? ms : 5_000;
    const deadline = Math.max(retryAfterByMethod.get(method) ?? 0, performance.now() + delay);
    retryAfterByMethod.set(method, deadline);
    return delay;
  }

  async function retryRateLimited(delay: number) {
    const backoff = Math.min(delay, 30_000) * (retryCount + 1);
    const jitter = Math.random() * 1000;
    logger.error?.(`Rate limited on ${method}, retry ${retryCount + 1}/${maxRetries} after backoff`);
    await sleep(backoff + jitter);
    return slackAPI(method, params, { ...options, retryCount: retryCount + 1 });
  }

  return decodeSlackSuccess(method, data);
}

type FileUploadOptions = Omit<SlackParams<"files.completeUploadExternal">, "files"> & {
  filename: string;
  title?: string;
  alt_txt?: string;
};

export class FileCompletionOutcomeUnknown extends Error {
  constructor(readonly fileId: string) {
    super("file_completion_outcome_unknown");
  }
}

export async function uploadFile(
  bytes: Uint8Array<ArrayBuffer>,
  { filename, title, alt_txt, ...share }: FileUploadOptions,
) {
  const credentials = loadTokensReadOnly();
  if (!credentials) throw new SlackCredentialsMissing();
  const options = { expectedToken: credentials.token, allowAutoRefresh: false };
  const { upload_url, file_id } = await slackAPI("files.getUploadURLExternal", {
    filename, length: bytes.byteLength, alt_txt,
  }, options);

  const url = URL.parse(upload_url);
  if (!url || url.protocol !== "https:" || url.origin !== "https://files.slack.com" || url.username || url.password) {
    throw new Error("invalid_upload_url");
  }

  let response: Response;
  try {
    response = await fetch(url, {
      method: "POST",
      headers: { "Content-Type": Bun.file(filename).type || "application/octet-stream" },
      body: bytes,
      redirect: "manual",
      signal: AbortSignal.timeout(30_000),
    });
    await response.body?.cancel();
  } catch {
    // A fetch error can include the one-use upload URL.
    throw new Error("file_upload_failed");
  }
  if (response.status !== 200) throw new Error(`Slack file upload failed (HTTP ${response.status})`);

  let completion: SlackSuccess<"files.completeUploadExternal">;
  try {
    // Slack finalizes a reservation only once. A lost reply can hide a share.
    completion = await slackAPI("files.completeUploadExternal", {
      files: [{ id: file_id, title }], ...share,
    }, { ...options, maxRetries: 0 });
  } catch (error) {
    if (error instanceof SlackCredentialsMissing || error instanceof Error && error.message === "session_changed") {
      throw error;
    }
    if (error instanceof SlackAPIRejection && error.httpStatus < 500 &&
        !["fatal_error", "internal_error", "file_update_failed", "request_timeout", "Slack API error"].includes(error.message)) {
      throw error;
    }
    throw new FileCompletionOutcomeUnknown(file_id);
  }
  const file = completion.files.find(item => item.id === file_id);
  if (!file) throw new FileCompletionOutcomeUnknown(file_id);
  return file;
}

/**
 * Resolve user ID to real name (with LRU caching)
 */
export async function resolveUser(userId: string | undefined, options: SlackRequestOptions = {}) {
  if (!userId) return "unknown";

  const cached = userCache.get(userId);
  if (cached) return cached;

  try {
    const result = await slackAPI("users.info", { user: userId }, options);
    const name = result.user?.real_name || result.user?.name || userId;
    userCache.set(userId, name);
    return name;
  } catch (e) {
    return userId;
  }
}

/**
 * Clear the user cache
 */
export function clearUserCache() {
  userCache.clear();
}

/**
 * Get user cache stats
 */
export function getUserCacheStats() {
  return userCache.stats();
}

/**
 * Format a Slack timestamp to ISO string
 */
export function formatTimestamp(ts: string | undefined) {
  const parsed = parseFloat(ts ?? "");
  if (!Number.isFinite(parsed)) return null;
  return new Date(parsed * 1000).toISOString();
}

/**
 * Convert ISO date to Slack timestamp
 */
export function toSlackTimestamp(isoDate: string) {
  return (new Date(isoDate).getTime() / 1000).toString();
}

/**
 * Sleep for rate limiting
 */
export function sleep(ms: number) {
  return new Promise<void>(resolve => setTimeout(resolve, ms));
}
