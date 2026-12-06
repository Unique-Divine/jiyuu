import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";

// Test double for the Rust executable. Only synthetic fixtures reach it.
export function fixtureCredentialStore(): () => void {
  const root = mkdtempSync(join(tmpdir(), "slack-mcp-credential-test-"));
  writeFileSync(join(root, "local-secret-store"), `#!/bin/sh
set -eu
[ "$1" = "--store" ]
case "$3" in
  put) test -p /dev/stdin; mkdir -p "$2"; cat > "$2/$4";;
  get) test -p /dev/stdout
       if [ ! -f "$2/$4" ]; then
         echo "local-secret-store: encrypted entry does not exist" >&2; exit 1
       fi
       cat "$2/$4";;
  remove) rm -f "$2/$4";;
  *) exit 2;;
esac
`, { mode: 0o700 });
  const previous = { BOKU_HOME: process.env.BOKU_HOME, PATH: process.env.PATH };
  process.env.BOKU_HOME = root;
  process.env.PATH = root + delimiter + (previous.PATH ?? "");
  return () => {
    for (const [key, value] of Object.entries(previous)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
    rmSync(root, { recursive: true, force: true });
  };
}
