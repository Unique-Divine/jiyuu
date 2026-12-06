import { expect, test } from "bun:test"
import { createHash } from "node:crypto"
import {
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"

test("missing npm binary recovers once and works offline from the verified cache", () => {
  const home = mkdtempSync(join(tmpdir(), "mcp-helper-test-"))
  const fixture = "synthetic-helper-binary"
  const target = `${process.platform}-${process.arch}`
  try {
    const version = "0.1.0"
    const program = join(home, "encrypt-secrets-helper.ts")
    copyFileSync(join(import.meta.dir, "encrypt-secrets-helper.ts"), program)
    writeFileSync(
      join(home, "encrypt-secrets-version.json"),
      JSON.stringify({
        version,
        assets: {
          [target]: {
            size: fixture.length,
            sha256: createHash("sha256").update(fixture).digest("hex"),
          },
        },
      }),
    )
    const npm = join(home, "node_modules", "@uniquedivine", "encrypt-secrets")
    const platformPackage = `${npm}-${target}`
    mkdirSync(npm, { recursive: true })
    mkdirSync(join(platformPackage, "bin"), { recursive: true })
    writeFileSync(join(npm, "index.js"), "")
    writeFileSync(join(platformPackage, "package.json"), "{}")
    const binary = join(platformPackage, "bin", "encrypt-secrets")
    writeFileSync(binary, "", { mode: 0o700 })

    const preload = join(home, "network.ts")
    writeFileSync(
      preload,
      `
      globalThis.fetch = async (url) => {
        if (process.env.FIXTURE_OFFLINE === "1") throw new Error("network offline");
        if (!String(url).startsWith("https://github.com/Unique-Divine/jiyuu/releases/download/encrypt-secrets/v0.1.0/")) {
          throw new Error("unexpected helper URL");
        }
        const response = new Response(process.env.FIXTURE_CORRUPT === "1" ? "bad" : "${fixture}");
        Object.defineProperty(response, "url", { value: "https://example.com/test" });
        return response;
      };
    `,
    )
    function resolve(offline: boolean, corrupt = false) {
      return Bun.spawnSync(
        [
          process.execPath,
          "--no-env-file",
          "-e",
          'console.log((await import("./encrypt-secrets-helper.ts")).resolveHelper())',
        ],
        {
          cwd: home,
          env: {
            PATH: "/usr/bin:/bin",
            BOKU_HOME: home,
            BUN_OPTIONS: "--preload=" + preload,
            FIXTURE_OFFLINE: offline ? "1" : "0",
            FIXTURE_CORRUPT: corrupt ? "1" : "0",
          },
        },
      )
    }

    expect(resolve(true).stdout.toString().trim()).toBe(binary)
    rmSync(binary)
    const downloaded = resolve(false)
    expect(downloaded.exitCode).toBe(0)
    const cache = downloaded.stdout.toString().trim()
    expect(readFileSync(cache, "utf8")).toBe(fixture)
    expect(resolve(true).stdout.toString().trim()).toBe(cache)
    writeFileSync(cache, "corrupt")
    expect(resolve(true).stderr.toString()).toContain("network offline")
    expect(resolve(false, true).stderr.toString()).toContain("checksum")
    expect(readFileSync(cache, "utf8")).toBe("corrupt")
  } finally {
    rmSync(home, { recursive: true, force: true })
  }
})
