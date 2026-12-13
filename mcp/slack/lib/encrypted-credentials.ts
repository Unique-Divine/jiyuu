import { lstatSync } from "node:fs";
import { storeCommand } from "./encrypt-secrets.ts";
import { homedir } from "node:os";
import { join } from "node:path";
import { slackRequestSignal } from "./slack-request.ts";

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

export class SlackCredentialReadError extends Error {
  static readonly nextAction = "Run slack-mcp --doctor to check the encrypt-secrets helper and the encrypted profile.";
}

export function tokenStoreDirectory(): string {
  return join(process.env.BOKU_HOME || join(homedir(), ".boku"),
    "slack-mcp", "secrets");
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function getEntry(entry: "default" | "health"): Record<string, unknown> | null {
  const directory = tokenStoreDirectory();
  try {
    lstatSync(directory);
  } catch (error) {
    if (error instanceof Error && "code" in error && error.code === "ENOENT") return null;
    throw error;
  }
  const bytes = storeCommand("get", directory, entry);
  if (!bytes) return null;
  try {
    const data: unknown = JSON.parse(bytes.toString("utf8"));
    if (isRecord(data)) return data;
  } catch {
    // Report malformed data without printing the payload.
  } finally {
    bytes.fill(0);
  }
  throw new SlackCredentialReadError("Invalid encrypted Slack profile. Run slack-mcp --setup");
}

function writeEntry(
  entry: "default" | "health",
  profile: CredentialPair | HealTelemetry,
): void {
  const input = Buffer.from(JSON.stringify(profile));
  try {
    storeCommand("put", tokenStoreDirectory(), entry, input);
  } finally {
    input.fill(0);
  }
}

function readPair(): CredentialPair | null {
  let data: ReturnType<typeof getEntry>;
  try {
    data = getEntry("default");
  } catch (error) {
    if (error instanceof SlackCredentialReadError) throw error;
    throw new SlackCredentialReadError("Could not read the encrypted Slack profile. Check the profile and the encrypt-secrets helper.");
  }
  if (!data) return null;
  const { token, cookie, updatedAt } = data;
  if (typeof token !== "string" || !token ||
      typeof cookie !== "string" || !cookie ||
      typeof updatedAt !== "string") {
    throw new SlackCredentialReadError("Invalid encrypted Slack profile. Run slack-mcp --setup");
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

export function credentialStatus(): { source: "encrypted"; available: boolean; error?: string } {
  try {
    return { source: "encrypted", available: readPair() !== null };
  } catch (error) {
    return {
      source: "encrypted",
      available: false,
      error: error instanceof SlackCredentialReadError ? error.message : "Could not read the encrypted Slack profile.",
    };
  }
}

export function saveTokens(token: string, cookie: string): void {
  writeEntry("default", { token, cookie, updatedAt: new Date().toISOString() });
}

export function clearTokens(): void {
  storeCommand("remove", tokenStoreDirectory(), "default");
  storeCommand("remove", tokenStoreDirectory(), "health");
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

export type AuthFetch = (url: string, init: RequestInit) => Promise<Response>;

export async function validateTokens(
  token: string,
  cookie: string,
  request: AuthFetch = fetch,
): Promise<AuthResult> {
  try {
    slackRequestSignal.getStore()?.throwIfAborted();
    const response = await request(
      "https://slack.com/api/auth.test",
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

export async function saveVerifiedTokens(
  token: string,
  cookie: string,
  request: AuthFetch = fetch,
): Promise<AuthResult & { valid: true }> {
  const result = await validateTokens(token, cookie, request);
  if (!result.valid) throw new Error(`Slack auth failed: ${result.error}`);
  saveTokens(token, cookie);
  return result;
}

export async function importVerifiedTokens(token: string, cookie: string, request?: AuthFetch): Promise<void> {
  const result = await validateTokens(token, cookie, request);
  if (!result.valid) throw new Error(`Slack credential migration failed: ${result.error}`);
  const input = Buffer.from(JSON.stringify({ token, cookie, updatedAt: new Date().toISOString() }));
  try {
    storeCommand("create", tokenStoreDirectory(), "default", input);
  } finally {
    input.fill(0);
  }
  const profile = readPair();
  if (!profile || profile.token !== token || profile.cookie !== cookie) {
    throw new Error("Encrypted Slack profile differs from the legacy login");
  }
}
