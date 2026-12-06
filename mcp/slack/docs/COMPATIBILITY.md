# Compatibility

| Runtime | Modes | Slack session setup |
|---|---|---|
| macOS (ARM64, x86-64) | stdio, web, Bun HTTP | Run setup. Chrome auto-refresh is available. |
| Linux and WSL (ARM64, x86-64) | stdio, web, Bun HTTP | Run setup and renew the profile when the Slack session expires. |
| Windows native | | Use the Linux installation in WSL. |

Run `bunx @uniquedivine/mcp-slack@latest --doctor` to verify the encrypted
profile and Slack connectivity. For remote operation, see
[Deployment Modes](DEPLOYMENT-MODES.md).
