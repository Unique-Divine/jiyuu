import { spawnSync } from "node:child_process";
import { homedir } from "node:os";
import { join } from "node:path";

interface CredentialPair {
  token: string;
  cookie: string;
  updatedAt: string;
}

interface HealTelemetry {
  updatedAt: string;
  lastAutoHealAttempt: string;
  lastAutoHealError: string | null;
  stuckSince: string | null;
}

type StoredCredentials = CredentialPair & Partial<HealTelemetry> & {
  source: "encrypted";
};
type AuthResult =
  | { valid: true; user?: string; team?: string; userId?: string }
  | { valid: false; error: string };

const bridge = {
  get: 'local-secret-store --store "$1" get "$2" | cat',
  put: 'cat | local-secret-store --store "$1" put "$2"',
  remove: 'local-secret-store --store "$1" remove "$2"',
};

export function tokenStoreDirectory(): string {
  return join(process.env.BOKU_HOME || join(homedir(), ".boku"),
    "slack-mcp", "secrets");
}

function storeCommand(
  action: keyof typeof bridge,
  entry: "default" | "health",
  input?: Buffer,
): Buffer | null {
  // Bun uses socket pairs for child stdio. The pipeline gives Rust a FIFO.
  const result = spawnSync("bash", ["-o", "pipefail", "-c", bridge[action],
    "slack-secret-store", tokenStoreDirectory(), entry], {
    input,
    env: { PATH: process.env.PATH ?? "/usr/local/bin:/usr/bin:/bin" },
    stdio: [input ? "pipe" : "ignore", "pipe", "pipe"],
    timeout: 5000,
  });
  if (result.status === 0) return result.stdout;
  const message = result.stderr?.toString().trim();
  if (action === "get" && message ===
      "local-secret-store: encrypted entry does not exist") return null;
  if (result.status === 127 || (isRecord(result.error) && result.error.code === "ENOENT")) {
    throw new Error("Install bash and local-secret-store on PATH to use Slack MCP");
  }
  throw new Error(`Could not ${action} the encrypted Slack profile`);
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function getEntry(entry: "default" | "health"): Record<string, unknown> | null {
  const bytes = storeCommand("get", entry);
  if (!bytes) return null;
  try {
    const data: unknown = JSON.parse(bytes.toString("utf8"));
    if (isRecord(data)) return data;
  } catch {
    // Report malformed data without printing the payload.
  } finally {
    bytes.fill(0);
  }
  throw new Error("Invalid encrypted Slack profile. Run slack-mcp --setup");
}

function writeEntry(
  entry: "default" | "health",
  profile: CredentialPair | HealTelemetry,
): void {
  const input = Buffer.from(JSON.stringify(profile));
  try {
    storeCommand("put", entry, input);
  } finally {
    input.fill(0);
  }
}

function readPair(): CredentialPair | null {
  const data = getEntry("default");
  if (!data) return null;
  const { token, cookie, updatedAt } = data;
  if (typeof token !== "string" || !token ||
      typeof cookie !== "string" || !cookie ||
      typeof updatedAt !== "string") {
    throw new Error("Invalid encrypted Slack profile. Run slack-mcp --setup");
  }
  return { token, cookie, updatedAt };
}

function readTelemetry(updatedAt: string): HealTelemetry | undefined {
  try {
    const data = getEntry("health");
    if (!data || data.updatedAt !== updatedAt) return;
    const { lastAutoHealAttempt, lastAutoHealError, stuckSince } = data;
    if (typeof lastAutoHealAttempt === "string" &&
        (typeof lastAutoHealError === "string" || lastAutoHealError === null) &&
        (typeof stuckSince === "string" || stuckSince === null)) {
      return { updatedAt, lastAutoHealAttempt, lastAutoHealError, stuckSince };
    }
  } catch {
    // Corrupt telemetry does not invalidate an otherwise usable profile.
  }
}

export function loadTokensReadOnly(options?: { telemetry?: boolean }): StoredCredentials | null {
  const pair = readPair();
  if (!pair) return null;
  const telemetry = options?.telemetry ? readTelemetry(pair.updatedAt) : undefined;
  return { ...pair, ...telemetry, source: "encrypted" };
}

export function credentialStatus(): { source: "encrypted"; available: boolean } {
  try {
    return { source: "encrypted", available: readPair() !== null };
  } catch {
    return { source: "encrypted", available: false };
  }
}

export function saveTokens(token: string, cookie: string): void {
  writeEntry("default", { token, cookie, updatedAt: new Date().toISOString() });
}

export function clearTokens(): void {
  storeCommand("remove", "default");
  storeCommand("remove", "health");
}

export function saveAutoHealTelemetry(
  { attemptAt, error }: { attemptAt: string; error: string | null },
): void {
  try {
    const pair = readPair();
    if (!pair) return;
    const prior = readTelemetry(pair.updatedAt);
    writeEntry("health", {
      updatedAt: pair.updatedAt,
      lastAutoHealAttempt: attemptAt,
      lastAutoHealError: error,
      stuckSince: error ? (prior?.stuckSince || attemptAt) : null,
    });
  } catch {
    // Telemetry should not prevent a Slack request from completing.
  }
}

export async function validateTokens(token: string, cookie: string): Promise<AuthResult> {
  try {
    const endpoint = new URL(
      process.env.SLACK_MCP_AUTH_TEST_URL || "https://slack.com/api/auth.test",
    );
    const slack = endpoint.origin === "https://slack.com" &&
      endpoint.pathname === "/api/auth.test";
    const loopback = endpoint.protocol === "http:" &&
      ["127.0.0.1", "::1", "[::1]", "localhost"].includes(endpoint.hostname);
    if (!slack && !loopback) return { valid: false, error: "auth.test_unavailable" };
    const response = await fetch(
      endpoint,
      {
        method: "POST",
        redirect: "error",
        signal: AbortSignal.timeout(10000),
        headers: {
          Authorization: `Bearer ${token}`,
          Cookie: `d=${cookie}`,
          "Content-Type": "application/json; charset=utf-8",
        },
        body: "{}",
      },
    );
    const result: unknown = await response.json();
    if (!isRecord(result) || result.ok !== true) {
      const code = isRecord(result) && typeof result.error === "string" &&
        /^[a-z_]{1,50}$/.test(result.error) ? result.error : "auth.test_failed";
      return { valid: false, error: code };
    }
    return {
      valid: true,
      user: typeof result.user === "string" ? result.user : undefined,
      team: typeof result.team === "string" ? result.team : undefined,
      userId: typeof result.user_id === "string" ? result.user_id : undefined,
    };
  } catch {
    return { valid: false, error: "auth.test_unavailable" };
  }
}

export async function saveVerifiedTokens(token: string, cookie: string): Promise<AuthResult & { valid: true }> {
  const result = await validateTokens(token, cookie);
  if (!result.valid) throw new Error(`Slack auth failed: ${result.error}`);
  saveTokens(token, cookie);
  return result;
}
