import { Client, GatewayIntentBits } from 'discord.js';
import { importDiscordToken, legacyDiscordToken, readDiscordToken, setupDiscordCredentials, verifyDiscordToken } from './credentials.js';
import { DiscordMCPServer, isDiscordReady } from './server.js';
import { StdioTransport, StreamableHttpTransport } from './transport.js';
import { HelperUnavailableError } from './encrypt-secrets-helper.js';
import { info, error } from './logger.js';
import { isLoopbackHost, resolveHttpHost } from './httpHost.js';

export async function runDiscordMcp({ legacyApp = false } = {}) {
    const args = process.argv.slice(2);
    function option(name: string): string | undefined {
        const index = args.indexOf(name);
        return index === -1 ? undefined : args[index + 1];
    }

    if (args.includes('--setup')) {
        try {
            await setupDiscordCredentials();
        } catch (cause) {
            error(cause instanceof Error ? cause.message : 'Discord setup failed');
            process.exitCode = 1;
        }
        return;
    }
    const inlineConfig = args.find(arg => arg.startsWith('--config='))?.slice('--config='.length);
    const config = inlineConfig ?? option('--config');
    const doctor = args.includes('--doctor');
    if (args.includes('--config') && (config === undefined || config.startsWith('--'))) {
        error('Legacy Discord --config has no bot token');
        process.exitCode = 1;
        return;
    }
    const transportName = (option('--transport') ?? 'stdio').toLowerCase();
    const shared = args.includes('--shared');
    if (shared && transportName !== 'http') {
        error('--shared requires --transport http');
        process.exit(1);
    }

    const host = resolveHttpHost(args, process.env);
    if (shared && (config !== undefined || !isLoopbackHost(host))) {
        error('Shared HTTP requires an encrypted Discord profile and a loopback host. Run --setup.');
        process.exit(1);
    }

    let token: string | undefined;
    try {
        token = readDiscordToken();
        if (doctor) {
            if (!token) {
                const sources = [config !== undefined ? '--config' : undefined,
                    process.env.DISCORD_TOKEN ? 'launch environment' : undefined].filter(Boolean);
                info('Helper available. Encrypted Discord profile missing.');
                info(sources.length
                    ? `Legacy sources: ${sources.join(', ')}. Launch Discord MCP to migrate the login.`
                    : 'Run mcp-discord --setup to enroll a Discord bot.');
                process.exitCode = 1;
                return;
            }
            await verifyDiscordToken(token);
            info('Helper available. Encrypted Discord bot profile authenticated.');
            return;
        }
    } catch (cause) {
        error(cause instanceof HelperUnavailableError || (doctor && cause instanceof Error)
            ? cause.message
            : 'Could not load the encrypted Discord profile. Check encrypt-secrets and run --setup.');
        process.exit(1);
    }
    try {
        if (!token) {
            const legacy = legacyDiscordToken(config);
            if (legacy) {
                await importDiscordToken(legacy);
                token = readDiscordToken();
                info('Migrated the existing Discord login into the encrypted profile.');
            }
        }
    } catch (cause) {
        error(cause instanceof Error ? cause.message : 'Discord credential migration failed');
        process.exit(1);
    }
    const requestedPort = Number.parseInt(option('--port') ?? '8080', 10);
    const port = legacyApp && !shared ? requestedPort || 8080 : requestedPort;
    if (shared && (!token?.trim() || !isLoopbackHost(host))) {
        error('Shared HTTP requires an encrypted Discord profile and a loopback host');
        process.exit(1);
    }
    if (transportName === 'http' && (!Number.isInteger(port) || port < 1 || port > 65535)) {
        error('HTTP port must be between 1 and 65535');
        process.exit(1);
    }

    const client = new Client({
        intents: [
            GatewayIntentBits.Guilds,
            GatewayIntentBits.GuildMessages,
            GatewayIntentBits.MessageContent,
            ...(legacyApp ? [] : [GatewayIntentBits.GuildMembers])
        ]
    });
    const isHttp = transportName === 'http';
    if (!isHttp && transportName !== 'stdio') {
        error(`Unknown transport type: ${transportName}. Falling back to stdio.`);
    }
    const transport = isHttp
        ? new StreamableHttpTransport({ port, host, isReady: shared ? () => isDiscordReady(client) : undefined })
        : new StdioTransport();
    const mcpServer = new DiscordMCPServer(client, transport, undefined, shared);

    let shuttingDown = false;
    async function shutdown(reason: string, exitCode = 0) {
        if (shuttingDown) return;
        shuttingDown = true;
        info(`Shutting down (${reason})`);
        const force = setTimeout(() => process.exit(exitCode), 3000);
        force.unref();
        try {
            await mcpServer.stop();
        } catch {
            error('Could not stop the MCP server');
        }
        process.exit(exitCode);
    }

    process.on('SIGINT', () => void shutdown('SIGINT'));
    process.on('SIGTERM', () => void shutdown('SIGTERM'));
    if (!isHttp) {
        process.stdin.on('close', () => void shutdown('stdin close'));
        process.stdin.on('end', () => void shutdown('stdin end'));
    }

    async function login() {
        if (!token) {
            info('No encrypted Discord profile. Run the local CLI with --setup.');
            return;
        }
        client.token = token;
        try {
            await client.login(token);
            info('Successfully logged in to Discord');
        } catch (err) {
            if (err instanceof Error && err.message.includes('Privileged intent provided is not enabled or whitelisted')) {
                error('Login failed: Enable the required privileged intents in the Discord Developer Portal.');
            } else {
                error('Could not log in to Discord');
            }
            if (shared) await shutdown('Discord login failed', 1);
        }
    }

    try {
        // Shared readiness probes and legacy app clients can connect while Discord logs in.
        const loginBeforeStart = !shared && !legacyApp;
        if (loginBeforeStart) await login();
        await mcpServer.start();
        info('MCP server started successfully');
        if (!loginBeforeStart) await login();
    } catch (err) {
        // Node system error codes identify bind failures without including credentials.
        const code = (err as NodeJS.ErrnoException)?.code;
        error(typeof code === 'string' && /^E[A-Z0-9_]+$/.test(code)
            ? `Could not start the MCP server (${code})`
            : 'Could not start the MCP server');
        await shutdown('startup failed', 1);
    }
}
