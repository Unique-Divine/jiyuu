import { expect, test } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { importDiscordToken, legacyDiscordToken, readDiscordToken } from "./credentials.js";
import { credentialFixture } from "./test-support/encryptedCredentials.js";

test("Discord validates a legacy bot and preserves a concurrent encrypted profile", async () => {
    const root = mkdtempSync(join(tmpdir(), "discord-credential-test-"));
    const keys = ["BOKU_HOME", "PATH", "DISCORD_TOKEN"] as const;
    const previous = keys.map(key => process.env[key]);
    Object.assign(process.env, credentialFixture(root));
    delete process.env.DISCORD_TOKEN;
    try {
        const token = legacyDiscordToken('{"DISCORD_TOKEN":"fixture-token"}')!;
        const accepted = async () => Response.json({ bot: true });
        await expect(importDiscordToken(token, async () => new Response(null, { status: 401 })))
            .rejects.toThrow("did not accept");
        expect(readDiscordToken()).toBeUndefined();
        await importDiscordToken(token, accepted);
        await expect(importDiscordToken("other-token", accepted)).rejects.toThrow("profile differs");
        expect(readDiscordToken()).toBe(token);
        process.env.DISCORD_TOKEN = "other-token";
        expect(() => legacyDiscordToken(token)).toThrow("sources disagree");
    } finally {
        for (const [index, key] of keys.entries()) {
            const value = previous[index];
            if (value === undefined) delete process.env[key];
            else process.env[key] = value;
        }
        rmSync(root, { recursive: true, force: true });
    }
});
