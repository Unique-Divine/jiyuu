import { chmodSync, mkdirSync, writeFileSync } from "node:fs";
import { delimiter, join } from "node:path";

// This executable is only used with synthetic test credentials.
export function credentialFixture(root: string, token?: string): Record<string, string> {
    const helper = join(root, "encrypt-secrets");
    writeFileSync(helper, `#!/bin/sh
if [ "$1" = --store ] && [ "$3" = get ] && [ -f "$2/$4" ]; then
    cat "$2/$4"
else
    echo 'encrypt-secrets: encrypted entry does not exist' >&2
    exit 1
fi
`);
    chmodSync(helper, 0o700);
    if (token) {
        const directory = join(root, "discord-mcp", "secrets");
        mkdirSync(directory, { recursive: true });
        writeFileSync(join(directory, "discord-token"), token);
    }
    return {
        BOKU_HOME: root,
        PATH: root + delimiter + (process.env.PATH ?? "/usr/bin:/bin"),
    };
}
