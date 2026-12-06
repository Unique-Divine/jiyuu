import { spawnSync } from "node:child_process"
import { resolveHelper } from "./encrypt-secrets-helper.ts"

export function storeCommand(
  action: "get" | "put" | "create" | "remove",
  store: string,
  entry: string,
  input?: Buffer,
): Buffer | null {
  const bridge = {
    get: '"$1" --store "$2" get "$3" | cat',
    put: 'cat | "$1" --store "$2" put "$3"',
    create: 'cat | "$1" --store "$2" put --if-absent "$3"',
    remove: '"$1" --store "$2" remove "$3"',
  }
  // The Unix pipeline supplies FIFOs even when Bun uses socket pairs for stdio.
  const result = spawnSync(
    "/bin/bash",
    [
      "-o",
      "pipefail",
      "-c",
      bridge[action],
      "encrypt-secrets",
      resolveHelper(action === "create"),
      store,
      entry,
    ],
    {
      input,
      env: { PATH: process.env.PATH ?? "/usr/local/bin:/usr/bin:/bin" },
      stdio: [input ? "pipe" : "ignore", "pipe", "pipe"],
      timeout: 5000,
    },
  )
  if (result.status === 0) return result.stdout
  if (
    action === "create" &&
    result.stderr?.toString().trim() ===
      "encrypt-secrets: encrypted entry already exists"
  )
    return null
  if (
    action === "get" &&
    result.stderr?.toString().trim() ===
      "encrypt-secrets: encrypted entry does not exist"
  ) {
    return null
  }
  if (result.status === 127)
    throw new Error("The encrypt-secrets executable is missing")
  throw new Error(`Could not ${action} the encrypted profile`)
}
