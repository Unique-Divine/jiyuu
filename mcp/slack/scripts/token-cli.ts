#!/usr/bin/env bun
/**
 * Token CLI - Manage Slack tokens
 */

import {
  clearTokens,
  loadTokensReadOnly,
  saveVerifiedTokens,
  validateTokens,
} from "../lib/encrypted-credentials.ts";
import { extractFromChrome } from "../lib/token-store.js";
import { createSetupPrompts } from "../lib/setup-prompts.ts";

const command = process.argv[2];

async function main() {
  switch (command) {
    case "status":
      await showStatus();
      break;
    case "refresh":
      await manualRefresh();
      break;
    case "auto":
      await autoExtract();
      break;
    case "clear":
      clearTokens();
      console.log("Encrypted Slack profile cleared");
      break;
    default:
      console.log("Usage: token-cli.ts <command>");
      console.log("");
      console.log("Commands:");
      console.log("  status   Check current token status");
      console.log("  refresh  Manually enter new tokens");
      console.log("  auto     Auto-extract from Chrome");
      console.log("  clear    Remove all stored tokens");
  }
}

async function showStatus() {
  const creds = loadTokensReadOnly();
  if (!creds) {
    console.log("No tokens found");
    console.log("");
    console.log("Run one of:");
    console.log("  npm run tokens:auto    (with Slack open in Chrome)");
    console.log("  npm run tokens:refresh (manual entry)");
    return;
  }

  console.log("Token source:", creds.source);
  console.log("");

  const result = await validateTokens(creds.token, creds.cookie);
  if (!result.valid) {
    console.log("Status: INVALID");
    console.log("Error:", result.error);
    process.exitCode = 1;
    return;
  }
  console.log("Status: VALID");
  console.log("User:", result.user);
  console.log("Team:", result.team);
  console.log("User ID:", result.userId);
}

async function manualRefresh() {
  const rl = createSetupPrompts();

  console.log("Manual Token Entry");
  console.log("==================");
  console.log("");
  console.log("Get tokens from Chrome DevTools:");
  console.log("1. Open https://app.slack.com");
  console.log("2. F12 → Application → Cookies → find 'd' cookie");
  console.log("3. F12 → Console → run:");
  console.log("   JSON.parse(localStorage.localConfig_v2).teams[Object.keys(JSON.parse(localStorage.localConfig_v2).teams)[0]].token");
  console.log("");

  let token: string;
  let cookie: string;
  try {
    token = await rl.secret("Enter XOXC token: ");
    cookie = await rl.secret("Enter XOXD cookie: ");
  } finally {
    rl.close();
  }

  if (!token.startsWith("xoxc-") || !cookie.startsWith("xoxd-")) {
    console.log("");
    console.log("Invalid tokens. Token should start with xoxc-, cookie with xoxd-");
    process.exit(1);
  }

  const result = await saveVerifiedTokens(token, cookie);
  console.log("Encrypted profile saved for:", result.user, "@", result.team);
}

async function autoExtract() {
  console.log("Attempting Chrome auto-extraction...");
  console.log("");
  console.log("Make sure:");
  console.log("  - Chrome is running");
  console.log("  - Slack tab is open (app.slack.com)");
  console.log("  - You're logged in");
  console.log("");

  const tokens = extractFromChrome();
  if (!tokens) {
    console.log("Failed to extract tokens from Chrome.");
    console.log("Try manual entry: npm run tokens:refresh");
    process.exit(1);
  }

  const result = await saveVerifiedTokens(tokens.token, tokens.cookie);
  console.log("Encrypted profile saved for:", result.user, "@", result.team);
}

main().catch(e => {
  console.error("Error:", e instanceof Error ? e.message : "Slack setup failed");
  process.exit(1);
});
