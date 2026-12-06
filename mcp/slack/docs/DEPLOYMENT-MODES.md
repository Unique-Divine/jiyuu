# Deployment Modes

Use this guide to choose the right operating mode before rollout.

## Quick Chooser

- Choose `stdio` for personal self-hosted use in Claude Desktop/Claude Code.
- Choose local `web` for browser workflows and manual Slack browsing.
- Choose hosted HTTP only when you need remote execution and can handle token operations.
- Choose Smithery/Worker only when your consumers require registry-hosted MCP transport.

## Mode Matrix

| Mode | Start Command | Best For | Auth Material | Exposure | Notes |
|------|---------------|----------|---------------|----------|-------|
| Local MCP (`stdio`) | `bunx @uniquedivine/mcp-slack@latest` | Individual daily usage in Claude | Encrypted profile via `encrypt-secrets` | Local process | 26 tools: 25 Slack tools plus `mcp_info`. |
| Local Web UI (`web`) | `bunx @uniquedivine/mcp-slack@latest web` | Browser-first usage, manual search/send | Same as above + generated API key | `localhost` by default | Useful when MCP is not available |
| Hosted MCP (`http`) | `bun src/server-http.js` | Controlled hosted integration | Encrypted Slack profile + separate HTTP bearer token | Remote endpoint | `/mcp` requires a bearer token. The `_unsafe` tools need `SLACK_MCP_ENABLE_UNSAFE_TOOLS=true`. |
| Smithery/Worker | `wrangler deploy` + Smithery publish flow | Registry distribution for hosted consumers | Legacy query/env token handoff | Remote endpoint | Separate from the npm installation |

## Team Deployment Guidance

If you are deploying for more than one operator:

1. Start with one maintainer on local `stdio`.
2. Document token lifecycle and rotation ownership.
3. Define support window and incident contact before enabling hosted mode.
4. Validate `/health` and MCP initialize responses on every release.

## Release Checklist by Mode

### Local `stdio`

1. `bunx @uniquedivine/mcp-slack@latest --status`
2. `bunx @uniquedivine/mcp-slack@latest --help`
3. Confirm tool list in Claude client.

### Local `web`

1. `bunx @uniquedivine/mcp-slack@latest web`
2. Verify API key generation at `~/.slack-mcp-api-key`.
3. Verify `/health`, `/conversations`, and `/search` endpoints.

### Hosted (`http` or Worker)

1. Verify `version` parity across `package.json`, server metadata, and health responses.
2. Verify HTTP auth behavior:
   - missing `SLACK_MCP_HTTP_AUTH_TOKEN` returns `503`
   - bad bearer token returns `401`
   - valid bearer token succeeds
3. Verify CORS behavior:
   - denied by default
   - allowed origins work when listed in `SLACK_MCP_HTTP_ALLOWED_ORIGINS`
4. Confirm `slack_get_thread`, `slack_search_messages`, and `slack_users_info` behavior.
5. For Bun HTTP, run setup as the runtime user and verify that it can load the encrypted Slack profile.
