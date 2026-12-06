# Architecture

## Slack Session Credentials

Slack MCP uses your Slack browser session and inherits its permissions. The
stdio server, local web UI, and Bun HTTP server load the encrypted profile via
`encrypt-secrets`. Run `bunx @uniquedivine/mcp-slack@latest --setup` as the user
that will run the server. The profile lives under `$BOKU_HOME/slack-mcp/secrets`
(or `~/.boku/slack-mcp/secrets`).

On macOS, Chrome auto-refresh verifies a new session with Slack before saving it.
On Linux, rerun setup to refresh an expired session. The web UI and HTTP server
have separate credentials for authenticating requests to those services.

## Stability Features

### Zombie Process Protection
Background refresh timers use `unref()`:
```javascript
const timer = setInterval(refreshTokens, 4 * 60 * 60 * 1000);
timer.unref(); // Process can exit even if timer is pending
```
When Claude closes the MCP connection, the server exits cleanly.

### Race Condition Prevention
A mutex lock prevents concurrent Chrome extractions:
```javascript
if (refreshInProgress) return null;
refreshInProgress = true;
try { return extractFromChromeInternal(); }
finally { refreshInProgress = false; }
```

## Project Structure

```
slack-mcp-server/
├── src/
│   ├── server.js         # MCP server (stdio transport)
│   └── web-server.js     # REST API + Web UI
├── lib/
│   ├── token-store.js    # Encrypted profile and Chrome extraction
│   ├── slack-client.js   # API client, LRU cache, retry logic
│   ├── tools.js          # MCP tool definitions + safety annotations
│   └── handlers.js       # Tool implementations
├── public/
│   ├── index.html        # Web UI
│   └── demo.html         # Interactive demo
└── scripts/
    └── token-cli.ts      # Token management CLI
```

## Platform Support

The packaged helper supports macOS and Linux on ARM64 and x86-64. Chrome
auto-refresh requires macOS. On Windows, use the Linux install in WSL.
