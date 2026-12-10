import { createRequire } from "node:module"
import { dirname, join } from "node:path"

const platformPackages = {
  "linux-x64": "@uniquedivine/encrypt-secrets-linux-x64",
  "linux-arm64": "@uniquedivine/encrypt-secrets-linux-arm64",
  "darwin-x64": "@uniquedivine/encrypt-secrets-darwin-x64",
  "darwin-arm64": "@uniquedivine/encrypt-secrets-darwin-arm64",
} as const

function supported(target: string): target is keyof typeof platformPackages {
  return Object.hasOwn(platformPackages, target)
}

export function resolveBinary(): string {
  const target = `${process.platform}-${process.arch}`
  if (!supported(target)) {
    throw new Error(`encrypt-secrets does not support ${target}`)
  }
  const name = platformPackages[target]
  const require = createRequire(import.meta.url)
  try {
    const manifest = require.resolve(`${name}/package.json`)
    return join(dirname(manifest), "bin", "encrypt-secrets")
  } catch {
    throw new Error(
      `Missing ${name}. Reinstall with optional dependencies enabled`,
    )
  }
}
