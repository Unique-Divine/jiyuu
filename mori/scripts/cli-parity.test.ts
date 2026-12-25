import { describe, expect, test } from "bun:test"
import { chmod, mkdtemp, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import {
  checkExpectation,
  compare,
  daemonPids,
  diffLines,
  hookPayload,
  invocations,
  legacyInstallSeed,
  normalize,
  parseArgs,
  passed,
  projectName,
  reapDaemons,
  runParity,
  sideEnv,
  withAcceptedEnumValues,
  withoutJsonWhitespace,
  type Invocation,
} from "./cli-parity"

const CTX = {
  bin: "/build/mori",
  scratch: "/tmp/mori-bin-abc123",
  sideRoot: "/tmp/mori-bin-abc123/rs",
}

async function withDir<T>(fn: (dir: string) => Promise<T>): Promise<T> {
  const dir = await mkdtemp(join(tmpdir(), "cli-parity-"))
  try {
    return await fn(dir)
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
}

// A stand-in binary: a shell script that prints its program name and a
// version for --version, prints every string the invocations expect for
// any other command (with the project name taken from its working
// directory, the fixture copy), and answers MCP requests line by line.
// `version` and `extra` let a test make one side differ; `exitCode` makes
// every command fail.
function fakeBinary(
  name: string,
  opts: {
    version?: string
    extra?: string
    exitCode?: number
    endBeforeResponse?: 1 | 6
    installHooks?: boolean
  } = {},
): string {
  const code = opts.exitCode ?? 0
  return `#!/bin/sh
if [ "$1" = --version ]; then echo "${name} ${opts.version ?? "0.13.0"}"; exit ${code}; fi
project=$(pwd | sed 's#^/##; s#/#-#g')
if [ "$#" -eq 0 ]; then
  while IFS= read -r line; do
    ${opts.endBeforeResponse === undefined ? "" : `case "$line" in *'"id":${opts.endBeforeResponse}'*) exit ${code} ;; esac`}
    case "$line" in
      *'"id":1'*) echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","serverInfo":{"name":"${name}","version":"0.13.0"}}}' ;;
      *'"id":2'*) echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"index_repository"},{"name":"search_graph"},{"name":"trace_path"}]}}' ;;
      *'"id":3'*) printf '{"jsonrpc":"2.0","id":3,"result":{"projects":["%s"]}}\n' "$project" ;;
      *'"id":4'*) printf '{"jsonrpc":"2.0","id":4,"result":{"name":"helper","qn_prefix":"%s.py.util"}}\n' "$project" ;;
      *'"id":5'*) echo '{"jsonrpc":"2.0","id":5,"result":{"rows":["Twice Add","run helper","greet formatName"]}}' ;;
      *'"id":6'*) echo '{"jsonrpc":"2.0","id":6,"result":{"nodes":["Function"],"edges":["CALLS"]}}' ;;
    esac
  done
  exit ${code}
fi
if [ "$1" = update ]; then
  echo 'does not download or replace binaries' >&2
  echo '  mise install' >&2
  exit 1
fi
if [ "$1" = config ]; then
  case "$2:$3" in
    list:) echo 'Configuration: auto_index ui_port'; ${(opts.installHooks ?? name === "codebase-memory-mcp") ? "echo '  install_hooks             = true'" : ":"} ;;
    get:unknown_key|set:unknown_key) echo 'error: unknown config key: unknown_key' >&2; echo 'Known keys: auto_index${(opts.installHooks ?? name === "codebase-memory-mcp") ? " install_hooks" : ""} ui_port' >&2; exit 1 ;;
    set:ui_enabled) echo 'ui_enabled must be true or false' >&2; exit 1 ;;
    set:ui_port) echo 'ui_port must be a port between 1 and 65535' >&2; exit 1 ;;
    get:auto_index) cat "$CBM_CACHE_DIR/auto_index" 2>/dev/null || echo false ;;
    set:auto_index) echo true > "$CBM_CACHE_DIR/auto_index"; echo 'auto_index = true' ;;
    reset:auto_index) rm -f "$CBM_CACHE_DIR/auto_index"; echo 'auto_index reset to default' ;;
  esac
  exit ${code}
fi
echo "args: $*"
echo "at 2026-11-21T10:00:00Z cache=$CBM_CACHE_DIR"
echo 'Usage: projects: 0 projects: 1 "status":"indexed"'
echo '"nodes":37,"edges":57,"status":"indexed","route":"full","route_reason":"no_existing_db"'
echo '["Twice","Function" ["helper","Function" ["greet","Function"'
echo "Twice Add | run helper | greet formatName | Function | Python"
echo "callers: 2 | $project.py.app.run 1 | callees: 1 | $project.go.Add 1"
echo "project: $project"
${opts.extra ?? ""}
exit ${code}
`
}

describe("normalize", () => {
  test("replaces the program name before a version, keeping the version", () => {
    expect(normalize("mori 0.13.0\n", CTX)).toBe("<PROGRAM> 0.13.0\n")
    expect(normalize("codebase-memory-mcp 0.14.5\n", CTX)).toBe(
      "<PROGRAM> 0.14.5\n",
    )
    expect(normalize("mori dev", CTX)).toBe("<PROGRAM> dev")
    // A bare program name in other text is left alone.
    expect(normalize("run codebase-memory-mcp cli", CTX)).toBe(
      "run codebase-memory-mcp cli",
    )
  })

  test("replaces paths, project names, times and durations", () => {
    const text =
      "/build/mori /tmp/mori-bin-abc123/rs/cache " +
      "tmp-mori-bin-abc123-repo /tmp/mori-bin-abc123/repo " +
      '2026-11-21T10:00:00.123+09:00 {"elapsed_ms":42,"nodes":7,' +
      '"duration_s":1.5,"timeout_ms":300}'
    expect(normalize(text, CTX)).toBe(
      "<BIN> <SIDE>/cache <SCRATCH>-repo <SCRATCH>/repo " +
        '<TIME> {"elapsed_ms":<MS>,"nodes":7,"duration_s":<MS>,' +
        '"timeout_ms":300}',
    )
  })

  test("replaces process ids and the daemon build fingerprint", () => {
    const text =
      "daemon: started (permanent, pid 4242)\n  pid: 4242\n" +
      "  build: 0.13.0 (59c8c4fecc06...)\n  rapid 7\n"
    expect(normalize(text, CTX)).toBe(
      "daemon: started (permanent, pid <PID>)\n  pid: <PID>\n" +
        "  build: 0.13.0 (<FINGERPRINT>...)\n  rapid 7\n",
    )
    expect(daemonPids(text)).toEqual([4242, 4242])
  })

  test("replaces the varying fields of an activation event", () => {
    const build =
      "59c8c4fecc06f525ddc2f4aeede859ab3f227dd387e7fdcfcdd6bcee47ed13b2"
    const event =
      '{"phase":"requested","requester_pid":1448853,' +
      `"timestamp_unix_s":1797760399,"source_build":"${build}",` +
      '"daemon_active_clients":0}'
    expect(normalize(event, CTX)).toBe(
      '{"phase":"requested","requester_pid":<PID>,' +
        '"timestamp_unix_s":<TIME>,"source_build":"<FINGERPRINT>",' +
        '"daemon_active_clients":0}',
    )
  })
})

describe("diff and compare", () => {
  test("lists only differing lines", () => {
    expect(diffLines("a\nb\nc", "a\nB\nc")).toBe("2 -c: b\n2 +mori: B")
    expect(diffLines("a", "a\nextra")).toBe("2 +mori: extra")
  })

  test("compare reports equality", () => {
    expect(compare("x", "same", "same")).toEqual({
      name: "x",
      same: true,
      diff: "",
      failures: [],
    })
    expect(compare("x", "a", "b").same).toBe(false)
    expect(passed(compare("x", "a", "a"))).toBe(true)
    expect(passed(compare("x", "a", "a", ["c: exit 1, expected 0"]))).toBe(
      false,
    )
  })

  test("checkExpectation reports exit codes and missing output", () => {
    const ok = { exitCode: 0, stdout: "callers: 2\n", stderr: "" }
    expect(checkExpectation(ok, { exit: 0, stdout: ["callers: 2"] })).toEqual(
      [],
    )
    expect(
      checkExpectation(
        { ...ok, exitCode: 1 },
        { exit: 0, stdout: ["callers: 2", "Twice Add"] },
      ),
    ).toEqual(["exit 1, expected 0", 'stdout lacks "Twice Add"'])
  })
})

describe("invocations", () => {
  test("cover the fixed command list", () => {
    const repo = "/tmp/mori-bin-x/repo"
    const all = invocations(repo, projectName(repo))
    const names = all.filter((i) => !i.scope).map((i) => i.name)
    expect(names).toEqual([
      "--version",
      "--help",
      "update",
      "config list",
      "config get default",
      "config set",
      "config get stored value",
      "config reset",
      "config get reset value",
      "config get unknown key",
      "config set unknown key",
      "config set bad boolean",
      "config set bad port",
      "cli list_projects (empty)",
      "cli index_repository",
      "cli list_projects",
      "cli search_graph",
      "cli query_graph",
      "cli trace_path helper inbound",
      "cli trace_path Twice outbound",
      "cli trace_path with repeated and literal edge types",
      "cli get_architecture",
      "cli search_graph with arguments from stdin",
      "cli search_graph with arguments from --args-file",
      "hook-augment",
      "mcp stdio initialization and graph reads",
    ])
    const perScope: Record<string, number> = {}
    for (const inv of all) {
      if (inv.scope) perScope[inv.scope] = (perScope[inv.scope] ?? 0) + 1
    }
    expect(perScope).toEqual({
      "unknown-command": 1,
      update: 2,
      "allow-root": 16,
      "cli-usage": 8,
      daemon: 11,
      "install-no-clients": 5,
      "install-clients": 3,
      "install-new-files": 1,
      "install-foreign": 1,
      "uninstall-empty": 4,
      "uninstall-dry-run": 2,
      "uninstall-yes": 2,
      "uninstall-no": 1,
      "uninstall-delete-indexes": 1,
      "uninstall-no-delete-indexes": 1,
      "uninstall-custom-dir": 1,
      "uninstall-errors": 1,
      "rovo-byte-content": 1,
      "continue-byte-content": 1,
      "openclaw-byte-content": 1,
    })
    expect(new Set(all.map((i) => i.name)).size).toBe(all.length)
    expect(projectName(repo)).toBe("tmp-mori-bin-x-repo")
    expect(JSON.parse(hookPayload(repo)).cwd).toBe(repo)
    const hook = invocations(repo, "p").find((i) => i.name === "hook-augment")
    expect(hook?.env).toEqual({ CBM_HOOK_DEADLINE_MS: "10000" })
    expect(
      invocations(repo, "p").filter(
        (inv) => !inv.scope && inv.expect.exit === 1,
      ),
    ).toHaveLength(5)
  })

  test("the legacy install seed is one well-formed file per path", () => {
    const seed = legacyInstallSeed()
    const paths = seed.map((entry) => entry.path)
    expect(new Set(paths).size).toBe(paths.length)
    expect(paths.every((path) => path.startsWith("home/"))).toBe(true)
    const configs = seed.filter((entry) => /\.jsonc?$/.test(entry.path))
    expect(configs.length).toBeGreaterThan(30)
    for (const entry of configs) JSON.parse(entry.content!)
    // The uninstaller owns an entry only when it starts the old binary.
    const owned = seed.filter((entry) =>
      entry.content?.includes("<SIDE>/home/.local/bin/codebase-memory-mcp"),
    )
    expect(owned.length).toBeGreaterThanOrEqual(40)
  })

  test("side environment holds only PATH and scratch dirs", () => {
    const env = sideEnv({ label: "c", bin: "/b", root: "/s/c" }, "/usr/bin")
    expect(env).toEqual({
      PATH: "/usr/bin",
      HOME: "/s/c/home",
      CBM_CACHE_DIR: "/s/c/cache",
      CBM_RUNTIME_DIR: "/s/c/rt",
    })
  })

  test("parseArgs needs both binaries", () => {
    expect(() => parseArgs(["--mori", "/m"], "/r")).toThrow("usage")
    expect(parseArgs(["--mori", "/m", "--c", "/c"], "/r")).toEqual({
      mori: "/m",
      c: "/c",
      fixture: "/r/tests/fixtures/parity-repo",
    })
    expect(() => parseArgs(["--bogus"], "/r")).toThrow("unknown")
  })
})

describe("runParity with stand-in binaries", () => {
  type FakeOpts = Parameters<typeof fakeBinary>[1]
  async function setup(dir: string, c: FakeOpts = {}, mori: FakeOpts = c) {
    const fixture = join(dir, "fixture")
    await Bun.write(join(fixture, "a.py"), "def a():\n    return 1\n")
    const cBin = join(dir, "codebase-memory-mcp")
    const moriBin = join(dir, "mori")
    await writeFile(cBin, fakeBinary("codebase-memory-mcp", c))
    await writeFile(moriBin, fakeBinary("mori", mori))
    await chmod(cBin, 0o755)
    await chmod(moriBin, 0o755)
    // The stand-in answers the cases that share the default scope.
    const cases: typeof invocations = (repo, project) =>
      invocations(repo, project).filter((inv) => !inv.scope)
    return { fixture, c: cBin, mori: moriBin, cases }
  }

  test("binaries that differ only in name and paths pass", async () => {
    await withDir(async (dir) => {
      const results = await runParity(await setup(dir))
      expect(results.filter((r) => !passed(r))).toEqual([])
      expect(results.length).toBe(26)
    })
  })

  test("update help checks both sides despite the accepted output difference", async () => {
    await withDir(async (dir) => {
      const opts = await setup(dir)
      const cases: typeof invocations = (repo, project) =>
        invocations(repo, project).filter((inv) => inv.name === "update --help")
      await writeFile(opts.mori, `#!/bin/sh
echo 'Usage: mori update [OPTIONS]'
echo 'mise upgrade --no-prune github:Unique-Divine/jiyuu'
`)
      const matched = await runParity({ ...opts, cases })
      expect(matched.map(passed)).toEqual([true])
      await writeFile(opts.mori, "#!/bin/sh\nexit 0\n")
      const failed = await runParity({ ...opts, cases })
      expect(failed.map(passed)).toEqual([false])
    })
  })

  test("a real difference is reported", async () => {
    await withDir(async (dir) => {
      const opts = await setup(dir, {}, { extra: 'echo "only in mori" >&2' })
      const failed = (await runParity(opts)).filter((r) => !r.same)
      expect(failed.length).toBe(12)
      expect(failed[0]!.diff).toContain("+mori: only in mori")
    })
  })

  test("HOME files containing side-specific paths match", async () => {
    await withDir(async (dir) => {
      const opts = await setup(dir, { extra: 'echo "$HOME" > "$HOME/config"' })
      const results = await runParity(opts)
      expect(results.filter((r) => !passed(r))).toEqual([])
    })
  })

  test("only the C reference may list the retired install_hooks key", async () => {
    await withDir(async (dir) => {
      const opts = await setup(dir, {}, { installHooks: true })
      const failed = (await runParity(opts)).filter((r) => !passed(r))
      expect(failed.map((r) => r.name)).toEqual([
        "config list",
        "config get unknown key",
        "config set unknown key",
      ])
      for (const r of failed) expect(r.diff).toContain("install_hooks")
    })
  })

  test("a HOME file mode difference is reported", async () => {
    await withDir(async (dir) => {
      const opts = await setup(
        dir,
        { extra: 'touch "$HOME/config"; chmod 600 "$HOME/config"' },
        { extra: 'touch "$HOME/config"; chmod 644 "$HOME/config"' },
      )
      const failed = (await runParity(opts)).filter((r) => !r.same)
      expect(failed[0]!.diff).toContain('file 600 config ""')
      expect(failed[0]!.diff).toContain('file 644 config ""')
    })
  })

  test("a HOME file difference is reported", async () => {
    await withDir(async (dir) => {
      const opts = await setup(
        dir,
        {},
        { extra: 'echo changed > "$HOME/config"; chmod 644 "$HOME/config"' },
      )
      const failed = (await runParity(opts)).filter((r) => !r.same)
      expect(failed[0]!.diff).toContain('file 644 config "changed\\n"')
    })
  })

  test("a version mismatch is a difference", async () => {
    await withDir(async (dir) => {
      const opts = await setup(dir, { version: "dev" }, { version: "0.13.0" })
      const failed = (await runParity(opts)).filter((r) => !passed(r))
      expect(failed.map((r) => r.name)).toEqual(["--version"])
    })
  })

  test("identical failures on both sides fail the run", async () => {
    await withDir(async (dir) => {
      const results = await runParity(await setup(dir, { exitCode: 1 }))
      expect(results.every((r) => r.same)).toBe(true)
      expect(results.filter((r) => passed(r))).toHaveLength(5)
      const index = results.find((r) => r.name === "cli index_repository")!
      expect(index.failures).toEqual([
        "c: exit 1, expected 0",
        "rs: exit 1, expected 0",
      ])
    })
  })

  test.each([
    [1, "initialize"],
    [6, "tools/call"],
  ] as const)(
    "matching streams missing response %i fail with request diagnostics",
    async (id, method) => {
      await withDir(async (dir) => {
        const results = await runParity(
          await setup(dir, { endBeforeResponse: id }),
        )
        const failed = results.filter((r) => !passed(r))
        expect(failed).toHaveLength(1)
        expect(failed[0]!.failures).toEqual([
          `c: ${method} id=${id}: EOF before response`,
          `rs: ${method} id=${id}: EOF before response`,
        ])
      })
    },
  )

  // The stand-in's `extra` prints its arguments and the files below HOME.
  const show = 'echo "seen: $*"; cat "$HOME"/* 2>/dev/null'
  const one = (inv: Partial<Invocation>): Invocation => ({
    name: "case",
    args: ["cli"],
    expect: { exit: 0 },
    ...inv,
  })

  test("seeds and <SIDE> resolve to each side's own root", async () => {
    await withDir(async (dir) => {
      const opts = await setup(dir, { extra: show })
      const results = await runParity({
        ...opts,
        cases: () => [
          one({
            args: ["cli", "<SIDE>/home/a"],
            seed: [
              { path: "home/a", content: "root <SIDE>\n", mode: 0o600 },
              { path: "home/d" },
            ],
            expect: {
              exit: 0,
              stdout: ["seen: cli <SIDE>/home/a", "root <SIDE>"],
            },
          }),
        ],
      })
      expect(results.filter((r) => !passed(r))).toEqual([])
    })
  })

  test("a scope starts from empty directories", async () => {
    await withDir(async (dir) => {
      const opts = await setup(dir, { extra: show })
      const seed = [{ path: "home/a", content: "leaked\n" }]
      const results = await runParity({
        ...opts,
        cases: () => [
          one({
            name: "default",
            seed,
            expect: { exit: 0, stdout: ["leaked"] },
          }),
          one({
            name: "own",
            scope: "s",
            expect: { exit: 0, stdout: ["leaked"] },
          }),
          one({ name: "same", scope: "s", seed }),
          one({
            name: "later",
            scope: "s",
            expect: { exit: 0, stdout: ["leaked"] },
          }),
        ],
      })
      expect(results.filter((r) => !passed(r)).map((r) => r.name)).toEqual([
        "own",
      ])
    })
  })

  test("a known difference is checked per side, trees included", async () => {
    await withDir(async (dir) => {
      const opts = await setup(
        dir,
        { extra: 'echo "removed entry"' },
        { extra: 'echo "would remove entry"' },
      )
      const differs = {
        reason: "mori does not claim a removal on a dry run",
        reference: { exit: 0, stdout: ["removed entry"] },
      }
      const wanted = { exit: 0, stdout: ["would remove entry"] }
      const run = async (inv: Partial<Invocation>, mori = opts.mori) =>
        (await runParity({ ...opts, mori, cases: () => [one(inv)] }))[0]!
      expect((await run({ expect: wanted })).same).toBe(false)
      expect(passed(await run({ expect: wanted, differs }))).toBe(true)
      // Each side still has to print its own output.
      expect((await run({ expect: wanted, differs }, opts.c)).failures).toEqual(
        ['rs: stdout lacks "would remove entry"'],
      )
      const swapped = { ...differs, reference: wanted }
      expect(
        (await run({ expect: wanted, differs: swapped })).failures,
      ).toEqual(['c: stdout lacks "would remove entry"'])
    })
    // `stdoutOnly` still compares the exit code and stderr of the sides.
    for (const [extra, same] of [
      ["echo warned >&2", false],
      ["exit 3", false],
      ["echo quiet", true],
    ] as const) {
      await withDir(async (dir) => {
        const opts = await setup(dir, {}, { extra })
        const differs = {
          reason: "wording",
          reference: { exit: 0 },
          stdoutOnly: true,
        }
        const [result] = await runParity({
          ...opts,
          cases: () => [one({ differs, expect: { exit: 0 } })],
        })
        expect(result!.same).toBe(same)
      })
    }
    await withDir(async (dir) => {
      const opts = await setup(
        dir,
        { extra: 'echo c > "$HOME/record"' },
        { extra: 'echo mori > "$HOME/record"' },
      )
      const differs = { reason: "wording", reference: { exit: 0 } }
      const results = await runParity({
        ...opts,
        cases: () => [one({ differs })],
      })
      expect(results[0]!.diff).toContain('+mori: file 644 record "mori\\n"')
    })
  })

  test("a known byte-content difference checks both files exactly", async () => {
    await withDir(async (dir) => {
      const opts = await setup(
        dir,
        { extra: 'printf "c" >> "$HOME/record"' },
        { extra: 'printf "mori" >> "$HOME/record"' },
      )
      const seed = [{ path: "home/record", bytePrefix: [0xff] }]
      const reference = { exit: 0, files: [{ ...seed[0]!, content: "c" }] }
      const expected = { exit: 0, files: [{ ...seed[0]!, content: "mori" }] }
      const run = (expect: Invocation["expect"]) =>
        runParity({
          ...opts,
          cases: () => [
            one({
              seed,
              differs: { reason: "different bytes", reference },
              expect,
            }),
          ],
        })
      expect(passed((await run(expected))[0]!)).toBe(true)
      expect((await run(reference))[0]!.failures).toEqual([
        "rs: home/record does not contain the expected bytes",
      ])
    })
  })

  test("a known difference can leave the reference out", async () => {
    await withDir(async (dir) => {
      const opts = await setup(
        dir,
        { extra: 'echo ran > "$HOME/reference-ran"' },
        { extra: "echo 'unknown command' >&2" },
      )
      const kept: string[] = []
      const results = await runParity({
        ...opts,
        keep: true,
        log: (line) => kept.push(line),
        cases: () => [
          one({
            differs: { reason: "no such command there", reference: "skip" },
            expect: { exit: 0, stderr: ["unknown command"] },
          }),
        ],
      })
      expect(results.filter((r) => !passed(r))).toEqual([])
      const scratch = kept.at(-1)!.replace(/^kept /, "")
      try {
        expect(
          await Bun.file(join(scratch, "c/home/reference-ran")).exists(),
        ).toBe(false)
        expect(kept).toContain("differs on purpose  case")
      } finally {
        await rm(scratch, { recursive: true, force: true })
      }
    })
  })

  test("a tree named by the case is compared", async () => {
    await withDir(async (dir) => {
      const opts = await setup(
        dir,
        { extra: 'echo c > "$CBM_CACHE_DIR/record"' },
        { extra: 'echo mori > "$CBM_CACHE_DIR/record"' },
      )
      const run = (trees?: string[]) =>
        runParity({ ...opts, cases: () => [one({ trees })] })
      expect((await run())[0]!.same).toBe(true)
      expect((await run(["home", "cache"]))[0]!.diff).toContain(
        '+mori: file 644 record "mori\\n"',
      )
    })
  })

  test("jsonWhitespace files may differ in whitespace only", async () => {
    await withDir(async (dir) => {
      const write = (json: string) => `printf '%s' '${json}' > "$HOME/config"`
      const run = async (mori: string, jsonWhitespace?: string[]) => {
        const opts = await setup(
          dir,
          { extra: write('{"a": [1,\n  "b c"]}') },
          { extra: write(mori) },
        )
        const cases = () => [one({ jsonWhitespace })]
        return (await runParity({ ...opts, cases }))[0]!.same
      }
      expect(await run('{\n"a":[1,"b c"]}')).toBe(false)
      expect(await run('{\n"a":[1,"b c"]}', ["config"])).toBe(true)
      expect(await run('{"a": [1,\n  "b  c"]}', ["config"])).toBe(false)
    })
  })
})

describe("withoutJsonWhitespace", () => {
  test("leaves text that is not JSON alone", () => {
    expect(withoutJsonWhitespace('{ "a" : 1 }\n')).toBe('{"a":1}')
    expect(withoutJsonWhitespace("{ a: 1 }\n")).toBe("{ a: 1 }\n")
  })
})

describe("withAcceptedEnumValues", () => {
  test("adds the two values and touches no other enum", () => {
    const enums = (scope: string[], mode: string[]) =>
      JSON.stringify(
        [{ enum: scope }, { enum: mode }, { enum: ["files", "impact"] }],
        null,
        2,
      )
    const adr = ["outline", "get", "update"]
    expect(
      withAcceptedEnumValues(
        enums(
          ["files", "impact", "tests"],
          [...adr, "set_sections", "sections"],
        ),
      ),
    ).toBe(
      enums(
        ["files", "symbols", "impact", "tests"],
        [...adr, "store", "set_sections", "sections"],
      ),
    )
  })
})

describe("reapDaemons", () => {
  test("kills only a process that still runs the named binary", async () => {
    const proc = Bun.spawn(["sleep", "30"])
    try {
      expect(await reapDaemons([proc.pid], "/no/such/binary", 0)).toEqual([])
      expect(proc.killed).toBe(false)
      expect(await reapDaemons([proc.pid], "sleep", 200)).toEqual([proc.pid])
      await proc.exited
      expect(await reapDaemons([proc.pid], "sleep", 0)).toEqual([])
    } finally {
      proc.kill()
    }
  })
})
