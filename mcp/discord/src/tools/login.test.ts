import { afterEach, beforeEach, expect, test } from 'bun:test';
import { EventEmitter } from 'node:events';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { Client } from 'discord.js';
import { loginHandler } from './login.js';
import type { ToolContext } from './types.js';
import { credentialFixture } from '../test-support/encryptedCredentials.js';

let root: string;
let previous: Record<string, string | undefined>;

beforeEach(() => {
    root = mkdtempSync(join(tmpdir(), 'discord-login-'));
    previous = { BOKU_HOME: process.env.BOKU_HOME, PATH: process.env.PATH };
    Object.assign(process.env, credentialFixture(root));
});
afterEach(() => {
    for (const [key, value] of Object.entries(previous)) {
        if (value === undefined) delete process.env[key];
        else process.env[key] = value;
    }
    rmSync(root, { recursive: true, force: true });
});

test('rejects a token sent as a tool argument without echoing it', async () => {
    const result = await loginHandler({ token: 'secret-canary' }, {} as ToolContext);
    expect(result.isError).toBe(true);
    expect(JSON.stringify(result)).not.toContain('secret-canary');
});

test('reads the encrypted profile for login and suppresses gateway errors', async () => {
    credentialFixture(root, 'fixture-token');
    const gateway = new EventEmitter();
    let attempted: string | undefined;
    const client = Object.assign(gateway, {
        isReady: () => false,
        login: async (token: string) => {
            attempted = token;
            throw new Error(`Gateway failure includes ${token}`);
        }
    });
    const result = await loginHandler({}, { client: client as unknown as Client } as ToolContext);
    expect(attempted).toBe('fixture-token');
    expect(result.isError).toBe(true);
    expect(JSON.stringify(result)).not.toContain('fixture-token');
});
