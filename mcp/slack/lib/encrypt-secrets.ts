import { createRequire } from "node:module";
import { spawnSync } from "node:child_process";

function helperPath(): string {
  const require = createRequire(import.meta.url);
  let packagePath: string;
  try {
    packagePath = require.resolve("@uniquedivine/encrypt-secrets");
  } catch {
    // Source checkouts can use a local Cargo build on PATH.
    return "encrypt-secrets";
  }
  const helper: unknown = require(packagePath);
  if (typeof helper !== "object" || helper === null ||
      !("resolveBinary" in helper) || typeof helper.resolveBinary !== "function") {
    throw new Error("Invalid encrypt-secrets package");
  }
  const binary: unknown = helper.resolveBinary();
  if (typeof binary !== "string") throw new Error("Invalid encrypt-secrets executable path");
  return binary;
}

export function storeCommand(
  action: "get" | "put" | "remove",
  store: string,
  entry: string,
  input?: Buffer,
): Buffer | null {
  const bridge = {
    get: '"$1" --store "$2" get "$3" | cat',
    put: 'cat | "$1" --store "$2" put "$3"',
    remove: '"$1" --store "$2" remove "$3"',
  };
  // The Unix pipeline supplies FIFOs even when Bun uses socket pairs for stdio.
  const result = spawnSync("/bin/bash", ["-o", "pipefail", "-c", bridge[action],
    "encrypt-secrets", helperPath(), store, entry], {
    input,
    env: { PATH: process.env.PATH ?? "/usr/local/bin:/usr/bin:/bin" },
    stdio: [input ? "pipe" : "ignore", "pipe", "pipe"],
    timeout: 5000,
  });
  if (result.status === 0) return result.stdout;
  if (action === "get" &&
      result.stderr?.toString().trim() === "encrypt-secrets: encrypted entry does not exist") {
    return null;
  }
  if (result.status === 127) throw new Error("The encrypt-secrets executable is missing");
  throw new Error(`Could not ${action} the encrypted profile`);
}
