import { migrateSlackAtStartup } from "./legacy-credentials.ts";
import { checkTokenHealth } from "./slack-client.ts";
import { loadTokensReadOnly } from "./token-store.ts";

const BACKGROUND_REFRESH_INTERVAL = 4 * 60 * 60 * 1000;

export async function startSlackRuntime() {
  await migrateSlackAtStartup();
  // Check for credentials at startup
  const credentials = loadTokensReadOnly();
  if (!credentials) {
    console.error("WARNING: No Slack credentials found at startup");
    console.error("Use bunx @uniquedivine/mcp-slack --setup to configure credentials");
  } else {
    console.error(`Credentials loaded from: ${credentials.source}`);

    // Check token health on startup
    const health = await checkTokenHealth({ error: () => {} });
    if (health.warning) {
      console.error(`Token age: ${health.age_hours}h - ${health.message}`);
    }
  }

  // Background token health check (every 4 hours)
  const backgroundTimer = setInterval(async () => {
    try {
      const health = await checkTokenHealth({ error: () => {} });
      if (health.refreshed) {
        console.error("Background: tokens refreshed successfully");
      } else if (health.critical) {
        console.error("Background: tokens critical - open Slack in Chrome");
      }
    } catch {
      console.error("Background Slack token health check failed");
    }
  }, BACKGROUND_REFRESH_INTERVAL);
  backgroundTimer.unref();
  return () => clearInterval(backgroundTimer);
}
