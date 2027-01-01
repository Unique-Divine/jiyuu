#!/usr/bin/env bun
// CLI parity check: runs the same commands through `mori` and the C binary
// `codebase-memory-mcp` built from the same commit, and fails when their
// outputs differ after normalization.
//
// Usage (from mori/):
//   bun scripts/cli-parity.ts --mori PATH --c PATH [--fixture DIR] [--keep]
//     [--only TEXT]
//
// `--only` runs the cases whose name contains TEXT. Cases that share a scope
// depend on the ones before them.
//
// Each binary gets its own scratch HOME, CBM_CACHE_DIR and CBM_RUNTIME_DIR
// under one short mori-bin-* directory (the runtime dir holds a Unix
// socket, and macOS caps socket paths at 104 bytes). Both index the same copy
// of the fixture repository, so project names match. The environment passed
// to the binaries is built from scratch: only PATH comes from the caller.
//
// A case with a `scope` runs in its own home, cache and runtime directories,
// shared only with the cases of the same scope. `seed` writes files below the
// side root before the command runs, and `<SIDE>` in arguments, stdin,
// environment values, seed contents and expected output stands for that
// root.
//
// Normalization replaces the binary path and scratch directories with
// placeholders, the program name before a version with `<PROGRAM>` (the
// version itself must match), and ISO-8601 timestamps, elapsed-time fields,
// process ids and the daemon build fingerprint with placeholders. Everything
// else, including exit codes and stderr and the HOME file tree, must match.
//
// Matching output alone would pass when both binaries fail the same way, so
// each invocation also has fixed expectations on its exit code and output,
// checked on both sides.
//
// Where mori differs from the reference on purpose, the case says so in
// `differs`: the command output is then not compared, and each side has its
// own expectations. With `stdoutOnly` the exit code and stderr still are.
import {
  cp,
  lstat,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  readlink,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises"
import { tmpdir } from "node:os"
import { dirname, join, resolve } from "node:path"

export const PROGRAM_NAMES = ["mori", "codebase-memory-mcp"] as const

export interface Invocation {
  name: string
  args: string[]
  stdin?: string
  // Extra environment for this invocation only.
  env?: Record<string, string>
  // MCP stdio session: `args` start the server; `mcp` holds the requests.
  mcp?: McpRequest[]
  // Cases with the same scope share one fresh side root; cases without a
  // scope share the default one, in order.
  scope?: string
  // Written below the side root before the command runs.
  seed?: SeedEntry[]
  // Side directories whose file trees are compared. Default: home.
  trees?: string[]
  // Files, as paths below a tree, where the Rust build differs from the
  // reference on purpose in whitespace only. They are compared as parsed
  // JSON, so every value still has to match.
  jsonWhitespace?: string[]
  // After this command, every daemon the scope reported must have exited.
  reap?: boolean
  // Set where mori's output differs from the reference on purpose. The
  // command output is then not compared and `expect` applies to mori alone.
  // File trees are still compared.
  differs?: Difference
  expect: Expectation
  // Deliberate CLI behavior difference from the pinned C reference.
  rustExpect?: Expectation
}

export interface Difference {
  reason: string
  // What the reference must print, so the difference stays the known one.
  // "skip" leaves the reference out of the case: nothing of it is run.
  reference: Expectation | "skip"
  // The wording on stdout is the whole difference: the exit code and
  // stderr of the two sides are still compared.
  stdoutOnly?: boolean
}

// A file, or a directory when `content` is absent. `path` is relative to
// the side root, so it starts with home/, cache/ or rt/.
export interface SeedEntry {
  path: string
  content?: string
  // Bytes before the UTF-8 content, for fixtures with non-UTF-8 comments.
  bytePrefix?: number[]
  mode?: number
}

export interface Expectation {
  exit: number
  // Each string must appear in stdout.
  stdout?: string[]
  stderr?: string[]
  // Assert exact file bytes even when a deliberate change makes the trees
  // differ at this path. The file mode and other paths are still compared.
  files?: SeedEntry[]
}

export interface McpRequest {
  method: string
  id?: number
  params?: Record<string, unknown>
  expect?: string[]
}

export interface RunResult {
  exitCode: number | null
  stdout: string
  stderr: string
  failures?: string[]
}

export interface Side {
  label: string
  bin: string
  // Scratch root for this side: home/, cache/ and rt/ live below it.
  root: string
}

export interface NormalizeContext {
  bin: string
  scratch: string
  sideRoot: string
}

export interface Comparison {
  name: string
  same: boolean
  diff: string
  // Unmet expectations, as `<side>: <reason>`.
  failures: string[]
}

const ISO_TIME =
  /\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?/g
// JSON fields that carry wall-clock durations. Configuration values such as
// `timeout_ms` stay compared.
const ELAPSED_FIELD = /("(?:elapsed|duration)[a-z_]*":)\d+(\.\d+)?/g
// `daemon start`, `status` and `stop` print the daemon's process id.
const PID = /\b(pid:? )\d+/g
// `daemon status` prints 12 hex digits of a hash of the executable, which
// differs between any two builds.
const BUILD_FINGERPRINT = /(\bbuild: \S+ \()[0-9a-f]{12}(?=\.\.\.\))/g

// `uninstall` appends its steps to logs/activation-events.ndjson in the
// cache directory, with its process id, the Unix time and a hash of the
// executable.
const EVENT_PID = /("requester_pid":)\d+/g
const EVENT_TIME = /("timestamp_unix_s":)\d+/g
const EVENT_BUILD = /("source_build":")[0-9a-f]{64}(?=")/g

export const SIDE_TOKEN = "<SIDE>"

function escapeRegExp(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")
}

// The frozen registry still offers test impact and omits two values its
// handlers accept: detect_changes scope "symbols" and manage_adr mode "store".
// It also predates the list `possible_callers` of trace_path.
export function withCurrentRegistry(toolList: string): string {
  return toolList
    .replace(
      '"enum":["files","impact","tests"]',
      '"enum":["files","symbols","impact"]',
    )
    .replace(
      '"enum":["outline","get","update","set_sections","sections"]',
      '"enum":["outline","get","update","store","set_sections","sections"]',
    )
    .replace(
      "Rows keep qn/hop with explicit totals, relations, and continuations.",
      "Rows keep qn/hop with totals, relations, and continuations. " +
        "possible_callers, not in callers_total, come through an interface " +
        "or base method.",
    )
    .replace(
      "For outbound calls, list OVERRIDE implementations separately as " +
        "possible callees. Declared CALLS edges remain unchanged.",
      "Outbound: also list OVERRIDE implementations.",
    )
}

export function normalize(text: string, ctx: NormalizeContext): string {
  let out = text
  // Longest first: the side root sits inside the scratch dir.
  for (const [path, label] of [
    [ctx.sideRoot, "<SIDE>"],
    [ctx.scratch, "<SCRATCH>"],
    [ctx.bin, "<BIN>"],
  ] as const) {
    out = out.split(path).join(label)
  }
  // Project names are paths with `/` turned into `-`.
  const dashed = (path: string) => path.replace(/^\//, "").replaceAll("/", "-")
  out = out.split(dashed(ctx.sideRoot)).join("<SIDE>")
  out = out.split(dashed(ctx.scratch)).join("<SCRATCH>")
  const names = PROGRAM_NAMES.map(escapeRegExp).join("|")
  out = out.replace(
    new RegExp(
      `\\b(?:${names})(?= (?:v?\\d+\\.\\d+\\.\\d+[0-9A-Za-z.+-]*|dev)\\b)`,
      "g",
    ),
    "<PROGRAM>",
  )
  out = out.replace(ISO_TIME, "<TIME>")
  out = out.replace(ELAPSED_FIELD, "$1<MS>")
  out = out.replace(PID, "$1<PID>")
  out = out.replace(BUILD_FINGERPRINT, "$1<FINGERPRINT>")
  out = out.replace(EVENT_PID, "$1<PID>")
  out = out.replace(EVENT_TIME, "$1<TIME>")
  out = out.replace(EVENT_BUILD, "$1<FINGERPRINT>")
  // The Rust update command now drives mise (jiyuu#1648).
  out = out.replace(
    "mori update [--dry-run]\n                                      Upgrade Mori through mise",
    "mori update       Print the upgrade steps (mise and mori/v* releases)",
  )
  out = out.replace(
    "mise does not manage this Mori binary, so `mori update` cannot upgrade it.",
    "mori update does not download or replace binaries.",
  )
  return out
}

// A line diff that marks each differing line pair; enough to read a failure
// in CI logs without a diff dependency.
export function diffLines(
  a: string,
  b: string,
  labels = ["c", "mori"],
): string {
  const left = a.split("\n")
  const right = b.split("\n")
  const out: string[] = []
  const n = Math.max(left.length, right.length)
  for (let i = 0; i < n; i++) {
    if (left[i] === right[i]) continue
    if (left[i] !== undefined) out.push(`${i + 1} -${labels[0]}: ${left[i]}`)
    if (right[i] !== undefined) out.push(`${i + 1} +${labels[1]}: ${right[i]}`)
  }
  return out.join("\n")
}

export function formatResult(r: RunResult): string {
  return [
    `exit: ${r.exitCode}`,
    "--- stdout",
    r.stdout.trimEnd(),
    "--- stderr",
    r.stderr.trimEnd(),
  ].join("\n")
}

export function compare(
  name: string,
  c: string,
  mori: string,
  failures: string[] = [],
): Comparison {
  return {
    name,
    same: c === mori,
    diff: c === mori ? "" : diffLines(c, mori),
    failures,
  }
}

export function passed(cmp: Comparison): boolean {
  return cmp.same && cmp.failures.length === 0
}

// Reasons `result` misses `expect`; empty when it meets it.
export function checkExpectation(
  result: RunResult,
  expect: Expectation,
): string[] {
  const reasons = [...(result.failures ?? [])]
  if (result.exitCode !== expect.exit) {
    reasons.push(`exit ${result.exitCode}, expected ${expect.exit}`)
  }
  for (const needle of expect.stdout ?? []) {
    if (!result.stdout.includes(needle)) {
      reasons.push(`stdout lacks ${JSON.stringify(needle)}`)
    }
  }
  for (const needle of expect.stderr ?? []) {
    if (!result.stderr.includes(needle)) {
      reasons.push(`stderr lacks ${JSON.stringify(needle)}`)
    }
  }
  return reasons
}

export const MCP_REQUESTS: McpRequest[] = [
  {
    method: "initialize",
    id: 1,
    params: {
      protocolVersion: "2025-06-18",
      capabilities: {},
      clientInfo: { name: "cli-parity", version: "1" },
    },
    expect: ['"serverInfo"', '"protocolVersion": "2025-06-18"'],
  },
  { method: "notifications/initialized" },
  {
    method: "tools/list",
    id: 2,
    params: {},
    expect: [
      '"name": "index_repository"',
      '"name": "search_graph"',
      '"name": "trace_path"',
    ],
  },
]

function mcpReadRequests(project: string): McpRequest[] {
  return [
    ...MCP_REQUESTS,
    {
      method: "tools/call",
      id: 3,
      params: { name: "list_projects", arguments: { format: "json" } },
      expect: [project],
    },
    {
      method: "tools/call",
      id: 4,
      params: {
        name: "search_graph",
        arguments: { project, name_pattern: "^helper$", format: "json" },
      },
      expect: [`${project}.py.util`, '"helper"'],
    },
    {
      method: "tools/call",
      id: 5,
      params: {
        name: "query_graph",
        arguments: {
          project,
          query:
            "MATCH (f:Function)-[:CALLS]->(g:Function) " +
            "RETURN f.name, g.name ORDER BY f.name, g.name",
        },
      },
      expect: ["Twice Add", "run helper", "greet formatName"],
    },
    {
      method: "tools/call",
      id: 6,
      params: {
        name: "get_graph_schema",
        arguments: { project, format: "json" },
      },
      expect: ["Function", "CALLS"],
    },
  ]
}

export function hookPayload(repo: string): string {
  return JSON.stringify({
    session_id: "cli-parity",
    hook_event_name: "PreToolUse",
    tool_name: "Grep",
    tool_input: { pattern: "helper", path: repo },
    cwd: repo,
  })
}

// The fixed command list, with what each must print on the fixture.
// `project` is the fixture's project name.
export function invocations(repo: string, project: string): Invocation[] {
  const q = (
    name: string,
    tool: string,
    rest: string[],
    stdout: string[],
  ): Invocation => ({
    name,
    args: ["cli", tool, "--project", project, ...rest],
    expect: { exit: 0, stdout },
  })
  const helperSearch = { project, name_pattern: "^helper$", format: "json" }
  return [
    {
      name: "--version",
      args: ["--version"],
      expect: { exit: 0, stdout: [" "] },
    },
    {
      name: "--help",
      args: ["--help"],
      expect: { exit: 0, stdout: ["Usage:"] },
      // clap words the help its own way, so the text is not compared.
      rustExpect: { exit: 0, stdout: ["Usage:"] },
    },
    {
      name: "update",
      args: ["update"],
      env: { PATH: `${SIDE_TOKEN}/home/bin` },
      expect: { exit: 1, stderr: ["mise install"] },
    },
    {
      // No mise on PATH: the dry run makes the same ownership decision.
      name: "update --dry-run",
      scope: "update",
      args: ["update", "--dry-run"],
      env: { PATH: `${SIDE_TOKEN}/home/bin` },
      expect: { exit: 1, stderr: ["mise install"] },
    },
    {
      name: "update --help",
      scope: "update",
      args: ["update", "--help"],
      expect: { exit: 1, stderr: ["does not download or replace binaries"] },
      rustExpect: {
        exit: 0,
        stdout: ["Usage: mori update [OPTIONS]", "mise upgrade --no-prune"],
      },
    },
    {
      name: "config list",
      args: ["config", "list"],
      expect: { exit: 0, stdout: ["Configuration:", "auto_index", "ui_port"] },
    },
    {
      name: "config get default",
      args: ["config", "get", "auto_index"],
      expect: { exit: 0, stdout: ["false"] },
    },
    {
      name: "config set",
      args: ["config", "set", "auto_index", "true"],
      expect: { exit: 0, stdout: ["auto_index = true"] },
    },
    {
      name: "config get stored value",
      args: ["config", "get", "auto_index"],
      expect: { exit: 0, stdout: ["true"] },
    },
    {
      name: "config reset",
      args: ["config", "reset", "auto_index"],
      expect: { exit: 0, stdout: ["auto_index reset to default"] },
    },
    {
      name: "config get reset value",
      args: ["config", "get", "auto_index"],
      expect: { exit: 0, stdout: ["false"] },
    },
    {
      name: "config get unknown key",
      args: ["config", "get", "unknown_key"],
      expect: { exit: 1, stderr: ["error: unknown config key: unknown_key"] },
    },
    {
      name: "config set unknown key",
      args: ["config", "set", "unknown_key", "true"],
      expect: { exit: 1, stderr: ["error: unknown config key: unknown_key"] },
    },
    {
      name: "config set bad boolean",
      args: ["config", "set", "ui_enabled", "maybe"],
      expect: { exit: 1, stderr: ["ui_enabled must be true or false"] },
    },
    {
      name: "config set bad port",
      args: ["config", "set", "ui_port", "65536"],
      expect: {
        exit: 1,
        stderr: ["ui_port must be a port between 1 and 65535"],
      },
    },
    {
      name: "cli list_projects (empty)",
      args: ["cli", "list_projects"],
      expect: { exit: 0, stdout: ["projects: 0"] },
    },
    {
      name: "cli index_repository",
      args: ["cli", "--quiet", "index_repository", "--repo-path", repo],
      differs: {
        reason: "mori names the route of the run",
        reference: {
          exit: 0,
          stdout: ['"nodes":37,"edges":57', '"status":"indexed"'],
        },
        stdoutOnly: true,
      },
      expect: {
        exit: 0,
        stdout: [
          '"nodes":37,"edges":57',
          '"status":"indexed","route":"full","route_reason":"no_existing_db"',
        ],
      },
    },
    {
      name: "cli list_projects",
      args: ["cli", "list_projects"],
      expect: { exit: 0, stdout: ["projects: 1", project] },
    },
    q(
      "cli search_graph",
      "search_graph",
      [
        "--name-pattern",
        "^(Add|Twice|helper|run|greet|formatName)$",
        "--format",
        "json",
      ],
      ['["Twice","Function"', '["helper","Function"', '["greet","Function"'],
    ),
    q(
      "cli query_graph",
      "query_graph",
      [
        "--query",
        "MATCH (f:Function)-[:CALLS]->(g:Function) " +
          "RETURN f.name, g.name ORDER BY f.name, g.name",
      ],
      ["Twice Add", "run helper", "greet formatName"],
    ),
    q(
      "cli trace_path helper inbound",
      "trace_path",
      ["--function-name", "helper", "--direction", "inbound"],
      ["callers: 2", `${project}.py.app.run 1`],
    ),
    q(
      "cli trace_path Twice outbound",
      "trace_path",
      ["--function-name", "Twice", "--direction", "outbound"],
      ["callees: 1", `${project}.go.Add 1`],
    ),
    q(
      "cli trace_path with repeated and literal edge types",
      "trace_path",
      [
        "--function-name",
        "Twice",
        "--direction",
        "outbound",
        "--edge-types",
        "CALLS",
        '--edge_types=["USAGE","CALL_REFERENCE"]',
      ],
      [`${project}.go.Add`],
    ),
    q(
      "cli get_architecture",
      "get_architecture",
      [],
      [`project: ${project}`, "Function", "Python"],
    ),
    {
      name: "cli search_graph with arguments from stdin",
      args: ["cli", "search_graph"],
      stdin: JSON.stringify(helperSearch),
      expect: { exit: 0, stdout: ['["helper","Function"'] },
    },
    {
      name: "cli search_graph with arguments from --args-file",
      args: ["cli", "search_graph", "--args-file", "<SIDE>/home/args.json"],
      seed: [{ path: "home/args.json", content: JSON.stringify(helperSearch) }],
      expect: { exit: 0, stdout: ['["helper","Function"'] },
    },
    // The hook stops at a wall-clock deadline (2 s by default) and prints
    // only a timeout notice; a slow cold start on one side then reads as a
    // difference. The maximum deadline keeps the output deterministic. With
    // no daemon running it adds no graph context, so only the exit code is
    // fixed.
    {
      name: "hook-augment",
      args: ["hook-augment"],
      stdin: hookPayload(repo),
      env: { CBM_HOOK_DEADLINE_MS: "10000" },
      expect: { exit: 0 },
    },
    {
      name: "mcp stdio initialization and graph reads",
      args: [],
      mcp: mcpReadRequests(project),
      expect: { exit: 0 },
    },
    ...unknownCommandCases(),
    ...allowRootCases(),
    ...cliUsageCases(),
    ...daemonCases(),
    ...installCases(),
    ...uninstallCases(),
    ...nonUtf8ConfigCases(),
  ]
}

// Gives every case of a group the same scope, so the group runs in its own
// home, cache and runtime directories.
function scoped(
  scope: string,
  shared: Partial<Invocation>,
  cases: Invocation[],
): Invocation[] {
  return cases.map((inv) => ({ ...shared, ...inv, scope }))
}

const ok = (...stdout: string[]): Expectation => ({ exit: 0, stdout })
const fails = (...stderr: string[]): Expectation => ({ exit: 1, stderr })
// mori parses its command line with clap: a usage error exits 2 with clap's
// wording, where the reference exits 1 with its own.
const usageError = (...stderr: string[]): Expectation => ({ exit: 2, stderr })

// A leading word that names no command is an error in mori. The reference
// starts the MCP server for it and waits on stdin, so it is left out.
function unknownCommandCases(): Invocation[] {
  return scoped("unknown-command", {}, [
    {
      name: "unknown command",
      args: ["instal"],
      differs: {
        reason: "the reference starts the MCP server for an unknown command",
        reference: "skip",
      },
      expect: {
        exit: 2,
        stderr: ["unrecognized subcommand 'instal'", "'install'"],
      },
    },
  ])
}

// `allow-root` keeps its records in the cache directory, so these cases
// compare that tree too. /usr is one level below the root, which the policy
// refuses as too broad on every POSIX system. An approval stores a hash of
// the manifest, so the manifest names a directory outside the side root.
function allowRootCases(): Invocation[] {
  const allow = (name: string, args: string[], expect: Expectation) => ({
    name: `allow-root ${name}`,
    args: ["allow-root", ...args],
    expect,
  })
  const recorded = (path: string) => ok(`allowed root recorded: ${path}`)
  return scoped("allow-root", { trees: ["home", "cache"] }, [
    {
      ...allow("without arguments", [], {
        exit: 1,
        stdout: ["no allowed roots recorded"],
        stderr: ["usage: mori allow-root"],
      }),
      seed: [
        { path: "home/proj" },
        { path: "home/lib" },
        { path: "home/.ssh" },
        { path: "home/file", content: "not a directory\n" },
      ],
    },
    allow("--list (empty)", ["--list"], ok("no allowed roots recorded")),
    {
      ...allow("unknown option", ["--bogus"], fails("unknown option: --bogus")),
      rustExpect: usageError("unexpected argument '--bogus'"),
    },
    allow(
      "missing path",
      ["<SIDE>/home/missing"],
      fails("error: cannot resolve path: "),
    ),
    allow(
      "path that is a file",
      ["<SIDE>/home/file"],
      fails("error: not a directory: "),
    ),
    {
      ...allow(
        "two paths",
        ["<SIDE>/home/proj", "<SIDE>/home/lib"],
        fails("error: only one path may be given"),
      ),
      rustExpect: usageError("unexpected argument '<SIDE>/home/lib'"),
    },
    allow(
      "project directory",
      ["<SIDE>/home/proj"],
      recorded("<SIDE>/home/proj"),
    ),
    allow(
      "credential directory",
      ["<SIDE>/home/.ssh"],
      fails("re-run with --approve-sensitive"),
    ),
    allow(
      "--approve-sensitive",
      ["--approve-sensitive", "<SIDE>/home/.ssh"],
      recorded("<SIDE>/home/.ssh"),
    ),
    allow("broad directory", ["/usr"], fails("re-run with --approve-broad")),
    allow("--approve-broad", ["--approve-broad", "/usr"], recorded("/usr")),
    allow(
      "volume root",
      ["--approve-broad", "--approve-sensitive", "/"],
      fails("refused: path is a volume root"),
    ),
    allow(
      "--approve-manifest without a manifest",
      ["--approve-manifest", "<SIDE>/home/proj"],
      fails("refused: no .cbmpathwhitelist in "),
    ),
    {
      ...allow(
        "--approve-manifest",
        ["--approve-manifest", "<SIDE>/home/proj"],
        ok("manifest approved for <SIDE>/home/proj"),
      ),
      seed: [{ path: "home/proj/.cbmpathwhitelist", content: "/usr/lib\n" }],
    },
    allow(
      "--approve-manifest with a missing path",
      ["--approve-manifest", "<SIDE>/home/missing"],
      fails("error: cannot resolve path: "),
    ),
    allow(
      "--list",
      ["--list"],
      ok("allowed roots:", "(approved) ", "(approved broad) /usr"),
    ),
  ])
}

// Argument handling of `cli` that needs no index. The unknown-tool cases
// reach the daemon, which reports the tool as unknown.
function cliUsageCases(): Invocation[] {
  const cli = (name: string, args: string[], expect: Expectation) => ({
    name: `cli ${name}`,
    args: ["cli", ...args],
    expect,
  })
  return scoped("cli-usage", {}, [
    cli("--help", ["--help"], ok("Usage: mori cli")),
    cli("without a tool", [], fails("Usage: mori cli")),
    cli(
      "--quiet with --progress",
      ["--quiet", "--progress", "list_projects"],
      fails("--quiet cannot be combined with --progress"),
    ),
    cli("unknown tool", ["no_such_tool"], fails("unknown tool: no_such_tool")),
    cli(
      "unknown tool --help",
      ["no_such_tool", "--help"],
      fails("error: unknown tool 'no_such_tool'"),
    ),
    cli(
      "--args-file without a path",
      ["search_graph", "--args-file"],
      fails("error: --args-file requires a path argument"),
    ),
    cli(
      "--args-file with a missing file",
      ["search_graph", "--args-file", "<SIDE>/home/missing.json"],
      fails("error: cannot read args file "),
    ),
    cli(
      "raw JSON arguments",
      ["search_graph", '{"project":"none"}'],
      fails(
        "warning: passing raw JSON to 'cli search_graph' is deprecated",
        "project not found or not indexed",
      ),
    ),
  ])
}

// One daemon per side, in the scope's own runtime directory. `daemon stop`
// only asks the daemon to stop, so the case waits for the process to exit
// before the next status. `daemon --help` prints the top-level help in the
// reference and the help of `daemon` in mori.
function daemonCases(): Invocation[] {
  const daemon = (name: string, args: string[], expect: Expectation) => ({
    name: `daemon ${name}`,
    args: ["daemon", ...args],
    expect,
  })
  const usage = "usage: mori daemon <start|stop|status>"
  const notRunning: Expectation = { exit: 1, stdout: ["daemon: not running"] }
  return scoped("daemon", {}, [
    {
      ...daemon(
        "--help",
        ["--help"],
        ok("Usage:", "mori daemon <start|stop|status>"),
      ),
      rustExpect: ok("Usage: mori daemon [OPTIONS] <COMMAND>", "status"),
    },
    {
      ...daemon("without a subcommand", [], fails(usage)),
      rustExpect: usageError("'mori daemon' requires a subcommand"),
    },
    {
      ...daemon(
        "unknown option",
        ["status", "--bogus"],
        fails("error: unknown daemon option: --bogus", usage),
      ),
      rustExpect: usageError("unexpected argument '--bogus'"),
    },
    {
      ...daemon(
        "start with a bad port",
        ["start", "--port=0"],
        fails("error: --port requires a value between 1 and 65535"),
      ),
      rustExpect: usageError("invalid value '0' for '--port <N>'"),
    },
    daemon("status (not running)", ["status"], notRunning),
    daemon(
      "stop (not running)",
      ["stop"],
      ok("daemon: not running (nothing to stop)"),
    ),
    daemon("start", ["start"], ok("daemon: started (permanent, pid ")),
    daemon(
      "status (active)",
      ["status"],
      ok("daemon: active (permanent)", "  pid: ", "  build: "),
    ),
    daemon(
      "start (already active)",
      ["start"],
      ok("daemon: already active (permanent, pid "),
    ),
    { ...daemon("stop", ["stop"], ok("daemon: stopping (pid ")), reap: true },
    daemon("status (stopped)", ["status"], notRunning),
  ])
}

// The installer looks for agent programs on PATH, so these cases run with an
// empty PATH directory and find only what their seed puts under HOME.
const NO_AGENTS_ON_PATH: Partial<Invocation> = {
  env: { PATH: "<SIDE>/bin" },
}

// `install` registers the running binary with Claude Code and Codex when it
// finds them. One scope has neither client, one has both, and one holds a
// `mori-graph` entry that another program wrote.
function installCases(): Invocation[] {
  const install = (name: string, args: string[], expect: Expectation) => ({
    name: `install ${name}`,
    args: ["install", ...args],
    expect,
  })
  const byHand =
    "No Claude Code or Codex setup found. Register the server by hand:"
  const dryRun = "(dry-run \u2014 no files were modified)"
  const claude = "<SIDE>/home/.claude.json"
  const codex = "<SIDE>/home/.codex/config.toml"
  const registered = [
    `  Claude Code: registered mori-graph in ${claude}`,
    `  Codex: registered mori-graph in ${codex}`,
  ]
  const otherServer = { mcpServers: { other: { command: "other-server" } } }
  const foreign = {
    mcpServers: {
      "mori-graph": { command: "/opt/elsewhere/mori", args: ["x"] },
    },
  }
  return [
    ...scoped("install-no-clients", NO_AGENTS_ON_PATH, [
      {
        ...install("without clients", [], ok(byHand)),
        seed: [{ path: "bin" }],
      },
      install("--dry-run without clients", ["--dry-run"], ok(byHand, dryRun)),
      {
        ...install("--help", ["--help"], ok("usage: mori install [--dry-run]")),
        rustExpect: ok("Usage: mori install [OPTIONS]", "--dry-run"),
      },
      {
        ...install(
          "unknown option",
          ["--dry-run", "--bogus"],
          fails(
            "error: unknown install option: --bogus",
            "usage: mori install",
          ),
        ),
        rustExpect: usageError("unexpected argument '--bogus'"),
      },
      install(
        "with ignored answer flags",
        ["-y", "--yes", "-n", "--no"],
        ok(byHand),
      ),
    ]),
    ...scoped("install-clients", NO_AGENTS_ON_PATH, [
      {
        ...install(
          "--dry-run",
          ["--dry-run"],
          ok(`  Claude Code: would register mori-graph in ${claude}`, dryRun),
        ),
        seed: [
          { path: "bin" },
          {
            path: "home/.claude.json",
            content: JSON.stringify(otherServer, null, 2) + "\n",
            mode: 0o600,
          },
          {
            path: "home/.codex/config.toml",
            content:
              'model = "gpt-5"\n\n[mcp_servers.other]\ncommand = "other"\n',
            mode: 0o600,
          },
        ],
      },
      install("into Claude Code and Codex", [], ok(...registered)),
      install("a second time", [], ok(...registered)),
    ]),
    ...scoped("install-new-files", NO_AGENTS_ON_PATH, [
      {
        ...install("creating both config files", [], ok(...registered)),
        seed: [
          { path: "bin" },
          { path: "home/.claude/settings.json", content: "{}\n" },
          { path: "home/.codex" },
        ],
      },
    ]),
    ...scoped("install-foreign", NO_AGENTS_ON_PATH, [
      {
        ...install("over an entry another program wrote", [], {
          exit: 1,
          stderr: [
            `error: Claude Code: could not register mori-graph in ${claude}`,
          ],
        }),
        seed: [
          { path: "bin" },
          {
            path: "home/.claude.json",
            content: JSON.stringify(foreign) + "\n",
          },
        ],
      },
    ]),
  ]
}

const LEGACY_KEY = "codebase-memory-mcp"
const LEGACY_BIN = `<SIDE>/home/.local/bin/${LEGACY_KEY}`

// A scratch HOME as older codebase-memory-mcp installs left it, for every
// client `uninstall` knows: the marker each client is detected by, its MCP
// entry in the shape the installer wrote, managed instruction blocks, and
// the old binary. Every config also holds an entry or text of the user's
// own, which uninstall must keep. Skill files, agent profiles and hook
// scripts are matched against the installer's full text, so the seed holds
// edited copies, which uninstall keeps as well.
export function legacyInstallSeed(): SeedEntry[] {
  const seed: SeedEntry[] = []
  const file = (path: string, content: string, mode?: number) =>
    seed.push({ path: `home/${path}`, content, mode })
  const json = (path: string, value: unknown) =>
    file(path, JSON.stringify(value, null, 2) + "\n")
  // An MCP config: our entry and another server's below `section`.
  const mcp = (path: string, section: string[], entry: unknown) => {
    const servers = { other: { command: "other-server" }, [LEGACY_KEY]: entry }
    json(
      path,
      section.reduceRight<unknown>((inner, key) => ({ [key]: inner }), servers),
    )
  }
  const instructions = (path: string) =>
    file(
      path,
      "# My Notes\n\nKeep this line.\n\n" +
        `<!-- ${LEGACY_KEY}:start -->\nUse the code graph first.\n` +
        `<!-- ${LEGACY_KEY}:end -->\n\nAnd this one.\n`,
    )
  const skill = (dir: string) =>
    file(`${dir}/codebase-memory/SKILL.md`, "# Edited by the user\n")
  const tomlBlock = (extra = "") =>
    `# >>> ${LEGACY_KEY} MCP >>>\n[mcp_servers.${LEGACY_KEY}]\n` +
    `command = "${LEGACY_BIN}"\nargs = []\n${extra}` +
    `# <<< ${LEGACY_KEY} MCP <<<\n`

  const standard = { command: LEGACY_BIN, args: [] }
  const typed = (type: string) => ({ ...standard, type })
  const localArray = { command: [LEGACY_BIN], type: "local" }

  file(`.local/bin/${LEGACY_KEY}`, "#!/bin/sh\nexit 0\n", 0o755)
  file(".local/bin/install.sh", "#!/bin/sh\nexit 0\n", 0o755)
  // Aider has no config directory; it is detected by its program.
  file(".local/bin/aider", "#!/bin/sh\nexit 0\n", 0o755)

  // Claude Code
  mcp(".claude.json", ["mcpServers"], standard)
  mcp(".claude/.mcp.json", ["mcpServers"], standard)
  const hook = (command: string) => ({ type: "command", command })
  json(".claude/settings.json", {
    model: "opus",
    hooks: {
      PreToolUse: [
        { matcher: "Bash", hooks: [hook("~/bin/my-own-hook")] },
        {
          matcher: "Grep|Glob|Bash",
          hooks: [hook("~/.claude/hooks/cbm-code-discovery-gate")],
        },
      ],
    },
  })
  skill(".claude/skills")
  file(".claude/agents/codebase-memory.md", "# Edited by the user\n")

  // Codex
  file(
    ".codex/config.toml",
    'model = "gpt-5"\n\n' +
      tomlBlock('env_vars = ["CBM_CACHE_DIR", "CBM_RUNTIME_DIR"]\n') +
      '\n[mcp_servers.other]\ncommand = "other-server"\n',
  )
  instructions(".codex/AGENTS.md")
  skill(".codex/skills")

  // Gemini CLI and Antigravity share GEMINI.md.
  mcp(".gemini/settings.json", ["mcpServers"], standard)
  instructions(".gemini/GEMINI.md")
  mcp(".gemini/config/mcp_config.json", ["mcpServers"], standard)
  json(".gemini/antigravity-cli/settings.json", { hooks: {} })

  // OpenCode
  mcp(".config/opencode/opencode.json", ["mcp"], localArray)
  instructions(".config/opencode/AGENTS.md")
  skill(".config/opencode/skills")

  // Aider
  file(".aider.conf.yml", "read:\n  - <SIDE>/home/CONVENTIONS.md\n")
  instructions("CONVENTIONS.md")

  // The installer looks for Zed and VS Code under ~/Library on macOS.
  const mac = process.platform === "darwin"
  const zedDir = mac ? "Library/Application Support/Zed" : ".config/zed"
  const codeUserDir = mac
    ? "Library/Application Support/Code/User"
    : ".config/Code/User"

  // Zed, OpenHands and Warp share ~/.agents/skills.
  mcp(`${zedDir}/settings.json`, ["context_servers"], standard)
  instructions(`${zedDir}/AGENTS.md`)
  skill(".agents/skills")

  // KiloCode, with the config of its VS Code extension era.
  const kiloRules = "<SIDE>/home/.config/kilo/rules/codebase-memory-mcp.md"
  json(".config/kilo/kilo.jsonc", {
    instructions: ["~/notes.md", kiloRules],
    mcp: { other: { command: ["other-server"] }, [LEGACY_KEY]: localArray },
  })
  instructions(".config/kilo/rules/codebase-memory-mcp.md")
  mcp(
    `${codeUserDir}/globalStorage/kilocode.kilo-code/settings/` +
      "mcp_settings.json",
    ["mcpServers"],
    standard,
  )
  instructions(".kilocode/rules/codebase-memory-mcp.md")

  // VS Code and Copilot
  mcp(`${codeUserDir}/mcp.json`, ["servers"], typed("stdio"))
  mcp(".copilot/mcp-config.json", ["mcpServers"], typed("local"))
  instructions(".copilot/copilot-instructions.md")
  skill(".copilot/skills")

  // An entry under our name that starts another program is not ours.
  mcp(".cursor/mcp.json", ["mcpServers"], {
    command: "/opt/other/codebase-memory-mcp",
    args: [],
  })
  skill(".cursor/skills")

  mcp(".codeium/windsurf/mcp_config.json", ["mcpServers"], standard)
  instructions(".codeium/windsurf/memories/global_rules.md")

  // OpenClaw
  mcp(".openclaw/openclaw.json", ["mcp", "servers"], standard)
  instructions(".openclaw/workspace/AGENTS.md")
  instructions(".openclaw/workspace/TOOLS.md")

  mcp(".kiro/settings/mcp.json", ["mcpServers"], standard)
  instructions(".kiro/steering/codebase-memory.md")
  skill(".kiro/skills")

  // Junie holds one entry per tool profile.
  json(".junie/mcp/mcp.json", {
    mcpServers: {
      other: { command: "other-server" },
      [LEGACY_KEY]: standard,
      "codebase-memory-analysis": {
        command: LEGACY_BIN,
        args: ["--tool-profile=analysis"],
      },
      "codebase-memory-scout": {
        command: LEGACY_BIN,
        args: ["--tool-profile=scout"],
      },
    },
  })
  skill(".junie/skills")

  file(
    ".hermes/config.yaml",
    "model: default\nmcp_servers:\n  other:\n    command: other-server\n" +
      `  ${LEGACY_KEY}:\n    command: "${LEGACY_BIN}"\n`,
  )
  skill(".hermes/skills")

  mcp(".openhands/mcp.json", ["mcpServers"], standard)

  mcp(".augment/settings.json", ["mcpServers"], standard)
  instructions(".augment/rules/codebase-memory.md")

  // Cline, as a CLI and as an editor extension.
  mcp(".cline/mcp.json", ["mcpServers"], standard)
  instructions(".cline/rules/codebase-memory-mcp.md")
  skill(".cline/skills")

  seed.push({ path: "home/.warp" })

  mcp(".qwen/settings.json", ["mcpServers"], standard)
  instructions(".qwen/QWEN.md")
  skill(".qwen/skills")

  mcp(".factory/mcp.json", ["mcpServers"], typed("stdio"))
  instructions(".factory/AGENTS.md")
  skill(".factory/skills")

  mcp(".config/crush/crush.json", ["mcp"], typed("stdio"))
  instructions(".config/crush/codebase-memory.md")
  instructions(".config/crush/CRUSH.md")

  file(
    ".config/goose/config.yaml",
    "extensions:\n  other:\n    name: other\n    type: stdio\n" +
      `  ${LEGACY_KEY}:\n    name: ${LEGACY_KEY}\n    type: stdio\n` +
      `    cmd: "${LEGACY_BIN}"\n    args: []\n    enabled: true\n`,
  )
  instructions(".config/goose/.goosehints")

  file(
    ".vibe/config.toml",
    'active_model = "devstral"\n\n[[mcp_servers]]\nname = "other"\n' +
      'transport = "stdio"\ncommand = "other-server"\nargs = []\n\n' +
      `[[mcp_servers]]\nname = "${LEGACY_KEY}"\ntransport = "stdio"\n` +
      `command = "${LEGACY_BIN}"\nargs = []\n`,
  )
  instructions(".vibe/AGENTS.md")
  skill(".vibe/skills")

  file(".grok/config.toml", 'model = "grok"\n\n' + tomlBlock())
  instructions(".grok/rules/codebase-memory.md")
  skill(".grok/skills")

  // The clients of the agent registry.
  mcp(".qoder/settings.json", ["mcpServers"], standard)
  skill(".qoder/skills")
  mcp(".kimi-code/mcp.json", ["mcpServers"], standard)
  instructions(".kimi-code/AGENTS.md")
  skill(".kimi-code/skills")
  mcp(".gitlab/duo/mcp.json", ["mcpServers"], typed("stdio"))
  mcp(".rovodev/mcp.json", ["mcpServers"], {
    ...standard,
    transport: "stdio",
  })
  instructions(".rovodev/AGENTS.md")
  skill(".rovodev/skills")
  // Amp keeps the entry at the top level of a file beside its skill.
  mcp(".config/agents/skills/codebase-memory/mcp.json", [], standard)
  instructions(".config/amp/AGENTS.md")
  skill(".config/agents/skills")
  mcp(".config/devin/config.json", ["mcpServers"], standard)
  instructions(".config/devin/AGENTS.md")
  skill(".config/devin/skills")
  // An entry the user added a key to is reported and kept.
  mcp(".tabnine/mcp_servers.json", ["mcpServers"], {
    ...standard,
    env: { CBM_CACHE_DIR: "/data/cbm" },
  })
  file(
    ".continue/config.yaml",
    "name: local\nmcpServers:\n  - name: other\n    command: other-server\n" +
      `  - name: ${LEGACY_KEY}\n    command: "${LEGACY_BIN}"\n    args: []\n`,
  )
  mcp(".aws/amazonq/default.json", ["mcpServers"], standard)
  mcp(".codebuddy/.mcp.json", ["mcpServers"], standard)
  instructions(".codebuddy/CODEBUDDY.md")
  skill(".codebuddy/skills")
  mcp(".bob/mcp.json", ["mcpServers"], standard)
  mcp(".bob/mcp_settings.json", ["mcpServers"], standard)
  instructions(".bob/rules/codebase-memory.md")
  skill(".bob/skills")
  mcp(".pochi/config.jsonc", ["mcp"], standard)
  instructions(".pochi/README.pochi.md")
  skill(".pochi/skills")
  instructions(".pi/agent/AGENTS.md")
  skill(".pi/agent/skills")
  mcp(".omp/agent/mcp.json", ["mcpServers"], typed("stdio"))
  skill(".omp/agent/skills")
  mcp(".agentty/mcp.json", ["mcpServers"], standard)
  skill(".agentty/skills")
  return seed
}

// These documents contain an actual invalid UTF-8 byte in a comment.
// Rovo's reference resolver scans bytes. The Continue writer and the
// OpenClaw workspace lookup in the Rust build accept those bytes on purpose.
function nonUtf8ConfigCases(): Invocation[] {
  const yamlPrefix = [0x23, 0x20, 0xff, 0x0a]
  const jsonPrefix = [0x2f, 0x2f, 0x20, 0xff, 0x0a]
  const rovoPath = "home/.rovodev/custom.json"
  const rovoEntry = JSON.stringify({
    mcpServers: {
      [LEGACY_KEY]: { command: LEGACY_BIN, args: [], transport: "stdio" },
    },
  })
  const continuePath = "home/.continue/config.yaml"
  const other =
    "name: local\nmcpServers:\n  - name: other\n    command: other-server\n"
  const owned = `  - name: ${LEGACY_KEY}\n    command: "${LEGACY_BIN}"\n    args: []\n`
  const continueBefore = {
    path: continuePath,
    bytePrefix: yamlPrefix,
    content: other + owned,
  }
  const continueAfter = { ...continueBefore, content: other }
  const workspace = "home/workspace/AGENTS.md"
  const instructions =
    "keep\n" +
    `<!-- ${LEGACY_KEY}:start -->\nUse the graph first.\n<!-- ${LEGACY_KEY}:end -->\n` +
    "\nand this line.\n"
  const openclawPath = "home/.openclaw/openclaw.json"
  const openclawConfig = {
    path: openclawPath,
    bytePrefix: jsonPrefix,
    content: '{"agents":{"defaults":{"workspace":"~/workspace"}}}\n',
  }
  return [
    {
      name: "uninstall Rovo config with non-UTF-8 comment",
      args: ["uninstall", "-y"],
      scope: "rovo-byte-content",
      ...NO_AGENTS_ON_PATH,
      seed: [
        { path: "bin" },
        {
          path: "home/.rovodev/config.yml",
          bytePrefix: yamlPrefix,
          content: "mcp:\n  mcpConfigPath: ~/.rovodev/custom.json\n",
        },
        { path: rovoPath, content: rovoEntry },
      ],
      differs: {
        reason: "mori says removed only for what it removed",
        reference: {
          exit: 0,
          stdout: ["Rovo Dev CLI:", "Uninstall complete."],
        },
      },
      expect: {
        exit: 0,
        stdout: [
          "Rovo Dev CLI:",
          "removed canonical entry from <SIDE>/home/.rovodev/custom.json",
          "Uninstall complete.",
        ],
      },
    },
    {
      name: "uninstall Continue config with non-UTF-8 comment",
      args: ["uninstall", "-y"],
      scope: "continue-byte-content",
      ...NO_AGENTS_ON_PATH,
      seed: [{ path: "bin" }, continueBefore],
      differs: {
        reason:
          "the reference refuses non-UTF-8 content when publishing Continue's config",
        reference: {
          exit: 1,
          stdout: ["Uninstall finished with errors"],
          files: [continueBefore],
        },
      },
      expect: {
        exit: 0,
        stdout: [
          "removed canonical entry from <SIDE>/home/.continue/config.yaml",
          "Uninstall complete.",
        ],
        files: [continueAfter],
      },
    },
    {
      name: "uninstall OpenClaw workspace with non-UTF-8 config comment",
      args: ["uninstall", "-y"],
      scope: "openclaw-byte-content",
      ...NO_AGENTS_ON_PATH,
      seed: [
        { path: "bin" },
        openclawConfig,
        { path: workspace, content: instructions },
      ],
      differs: {
        reason: "the reference rejects the config at workspace lookup",
        reference: {
          exit: 1,
          stdout: [
            "workspace instructions unresolved",
            "Uninstall finished with errors",
          ],
          files: [{ path: workspace, content: instructions }],
        },
      },
      expect: {
        exit: 1,
        stdout: [
          "removed workspace instructions",
          "Uninstall finished with errors",
        ],
        files: [{ path: workspace, content: "keep\n\nand this line.\n" }],
      },
    },
  ]
}

// `uninstall` over the seeded HOME, one scope per flag set because each run
// changes the files. The cache holds one project index and its ADR sidecar,
// which only --delete-indexes removes, and the cache tree is compared too.
//
// The reference prints "removed" for every client it detects, also on a dry
// run and when nothing was there. mori says what each step did, so every
// case that reaches a client gives the reference's output and mori's.
function uninstallCases(): Invocation[] {
  const uninstall = (
    name: string,
    args: string[],
    reference: Expectation,
    mori?: Expectation,
  ): Invocation => ({
    name: `uninstall ${name}`,
    args: ["uninstall", ...args],
    expect: mori ?? reference,
    ...(mori && {
      differs: {
        reason: "mori says removed only for what it removed",
        reference,
        stdoutOnly: true,
      },
    }),
  })
  const seed: SeedEntry[] = [
    { path: "bin" },
    ...legacyInstallSeed(),
    { path: "cache/work-project.db", content: "index\n" },
    { path: "cache/work-project.db.adr.db", content: "decisions\n" },
  ]
  const shared = {
    ...NO_AGENTS_ON_PATH,
    trees: ["home", "cache"],
    // Removing a hook keeps the bytes of the entries that stay. The
    // reference prints the event array again, four spaces from column 0.
    jsonWhitespace: [".claude/settings.json"],
  }
  const done = "Uninstall complete."
  const dryRun = "(dry-run \u2014 no files were modified)"
  const found = "Found 1 index(es):"
  const kept = "Indexes kept in <SIDE>/cache."
  const removedBinary = `Removed ${LEGACY_BIN}`
  const wouldRemoveBinary = `Would remove ${LEGACY_BIN}`
  const wouldDeleteIndexes = "(dry-run \u2014 indexes would be deleted)"
  const preserved =
    "  mcp: preserved modified or foreign entry in " +
    "<SIDE>/home/.tabnine/mcp_servers.json"
  // One line per client, so a client the seed stops reaching fails the case.
  const clients = [
    "\n  removed PreToolUse + SessionStart + SubagentStart hooks\n",
    "Codex CLI: removed MCP config entry",
    "Gemini CLI: removed MCP config + hooks + instructions",
    "OpenCode: removed MCP config entry",
    "Antigravity: removed MCP config entry",
    "Aider: removed instructions + loader reference",
    "Zed: removed MCP config entry",
    "KiloCode: removed MCP config + instruction reference",
    "VS Code: removed MCP config entry",
    "Cursor: removed MCP config entry",
    "Windsurf: removed MCP config entry",
    "OpenClaw: removed MCP config entry",
    "Kiro: removed MCP config entry",
    "Junie: removed MCP config entry",
    "Hermes: removed MCP config entry",
    "OpenHands: removed MCP config entry",
    "Augment/Auggie: removed MCP config entry",
    "Cline: removed MCP config entry",
    "Cline IDE: removed MCP config entry",
    "\n  Warp skill: ",
    "Qwen Code: removed MCP config entry",
    "Copilot CLI: removed MCP config entry",
    "Factory Droid: removed MCP config entry",
    "Crush: removed MCP config entry",
    "Goose: removed MCP config entry",
    "Mistral Vibe: removed MCP config entry",
    "Grok Build: removed MCP config entry",
    ...[
      "Qoder CLI",
      "Kimi Code CLI",
      "GitLab Duo CLI",
      "Rovo Dev CLI",
      "Amp",
      "Devin CLI / Local",
      "Tabnine",
      "Continue / cn",
      "Amazon Q Developer IDE",
      "CodeBuddy Code CLI",
      "IBM Bob IDE",
      "IBM Bob Shell",
      "Pochi",
      "Pi",
      "Oh My Pi (omp)",
      "agentty",
    ].map((name) => `\n${name}:\n`),
  ]
  // mori's line for each step: `removed` in a real run and `may remove` in
  // a dry run. The seed's Cursor entry starts another program, so a real
  // run keeps it and finds none of ours. Cline IDE has no seeded entry, and
  // both runs say so.
  const moriClients = (verb: string) => [
    `\n  ${verb} PreToolUse + SessionStart + SubagentStart hooks\n`,
    `Gemini CLI: ${verb} MCP config + hooks + instructions\n`,
    `Aider: ${verb} instructions + loader reference\n`,
    `KiloCode: ${verb} MCP config + instruction reference\n`,
    verb === "removed"
      ? "Cursor: no MCP config entry to remove\n"
      : `Cursor: ${verb} MCP config entry\n`,
    "Cline IDE: no MCP config entry to remove\n",
    ...[
      "Codex CLI",
      "OpenCode",
      "Antigravity",
      "Zed",
      "VS Code",
      "Windsurf",
      "OpenClaw",
      "Kiro",
      "Junie",
      "Hermes",
      "OpenHands",
      "Augment/Auggie",
      "Cline",
      "Qwen Code",
      "Copilot CLI",
      "Factory Droid",
      "Crush",
      "Goose",
      "Mistral Vibe",
      "Grok Build",
    ].map((name) => `${name}: ${verb} MCP config entry\n`),
    ...clients.filter((line) => !line.includes("removed")),
  ]
  const removedClients = moriClients("removed")
  const dryClients = moriClients("may remove")
  const nothingLeft = "Codex CLI: no MCP config entry to remove\n"
  const over = (scope: string, cases: Invocation[]) =>
    scoped(
      scope,
      shared,
      cases.map((inv, i) => (i === 0 ? { ...inv, seed } : inv)),
    )
  return [
    ...scoped("uninstall-empty", shared, [
      {
        ...uninstall(
          "--help",
          ["--help"],
          ok("Usage: mori uninstall [options]"),
        ),
        seed: [{ path: "bin" }],
        rustExpect: ok("Usage: mori uninstall [OPTIONS]", "--delete-indexes"),
      },
      {
        ...uninstall(
          "unknown option",
          ["-y", "--bogus"],
          fails("error: unknown uninstall option: --bogus"),
        ),
        rustExpect: usageError("unexpected argument '--bogus'"),
      },
      {
        ...uninstall(
          "--dir without a path",
          ["--dir"],
          fails("error: --dir requires a non-empty path"),
        ),
        rustExpect: usageError("a value is required for '--dir <PATH>'"),
      },
      uninstall("-y with nothing installed", ["-y"], ok(done)),
    ]),
    ...over("uninstall-dry-run", [
      uninstall(
        "--dry-run",
        ["--dry-run"],
        ok(...clients, found, kept, done, dryRun),
        ok(...dryClients, found, kept, wouldRemoveBinary, done, dryRun),
      ),
      uninstall(
        "--dry-run --delete-indexes",
        ["--dry-run", "--delete-indexes"],
        ok(found, wouldDeleteIndexes, done, dryRun),
        ok(found, wouldDeleteIndexes, wouldRemoveBinary, done, dryRun),
      ),
    ]),
    ...over("uninstall-yes", [
      uninstall(
        "-y",
        ["-y"],
        ok(...clients, preserved, found, kept, removedBinary, done),
        ok(...removedClients, preserved, found, kept, removedBinary, done),
      ),
      uninstall(
        "-y a second time",
        ["-y"],
        ok(found, kept, done),
        ok(nothingLeft, found, kept, done),
      ),
    ]),
    ...over("uninstall-no", [
      uninstall(
        "-n",
        ["-n"],
        ok(...clients, found, kept, removedBinary, done),
        ok(...removedClients, found, kept, removedBinary, done),
      ),
    ]),
    ...over("uninstall-delete-indexes", [
      uninstall(
        "-y --delete-indexes",
        ["-y", "--delete-indexes"],
        ok(...clients, found, "Removed 1 index(es).", removedBinary, done),
        ok(
          ...removedClients,
          found,
          "Removed 1 index(es).",
          removedBinary,
          done,
        ),
      ),
    ]),
    ...over("uninstall-no-delete-indexes", [
      uninstall(
        "-n --delete-indexes",
        ["-n", "--delete-indexes"],
        ok(found, "Removed 1 index(es).", removedBinary, done),
        ok(
          ...removedClients,
          found,
          "Removed 1 index(es).",
          removedBinary,
          done,
        ),
      ),
    ]),
    ...scoped("uninstall-custom-dir", shared, [
      {
        ...uninstall(
          "--dir",
          ["-y", "--dir=<SIDE>/home/tools"],
          ok(`Removed <SIDE>/home/tools/${LEGACY_KEY}`, done),
        ),
        seed: [
          { path: "bin" },
          { path: `home/tools/${LEGACY_KEY}`, content: "old\n", mode: 0o755 },
          {
            path: `home/.local/bin/${LEGACY_KEY}`,
            content: "kept\n",
            mode: 0o755,
          },
        ],
      },
    ]),
    ...scoped("uninstall-errors", shared, [
      {
        ...uninstall(
          "-y over a config that does not parse",
          ["-y"],
          { exit: 1, stdout: ["Uninstall finished with errors"] },
          {
            exit: 1,
            stdout: [
              "Cursor: could not remove MCP config entry\n",
              "Uninstall finished with errors",
            ],
          },
        ),
        seed: [
          { path: "bin" },
          { path: "home/.cursor/mcp.json", content: '{ "mcpServers": [\n' },
        ],
      },
    ]),
  ]
}

export function projectName(repo: string): string {
  return repo.replace(/^\//, "").replaceAll("/", "-")
}

export function sideEnv(side: Side, path: string): Record<string, string> {
  return {
    PATH: path,
    HOME: join(side.root, "home"),
    CBM_CACHE_DIR: join(side.root, "cache"),
    CBM_RUNTIME_DIR: join(side.root, "rt"),
  }
}

const TIMEOUT_MS = 180_000

async function runOne(
  side: Side,
  inv: Invocation,
  cwd: string,
  env: Record<string, string>,
): Promise<RunResult> {
  if (inv.mcp) return runMcp(side, inv, cwd, env)
  const forSide = (text: string) => text.replaceAll(SIDE_TOKEN, side.root)
  const proc = Bun.spawn([side.bin, ...inv.args.map(forSide)], {
    cwd,
    env,
    stdin: inv.stdin === undefined ? "ignore" : new Blob([forSide(inv.stdin)]),
    stdout: "pipe",
    stderr: "pipe",
    timeout: TIMEOUT_MS,
  })
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ])
  return { exitCode, stdout, stderr }
}

// Sends each request and waits for its response before the next, so the
// server never sees EOF with work in flight. Responses are kept in order;
// server notifications in between are dropped.
async function runMcp(
  side: Side,
  inv: Invocation,
  cwd: string,
  env: Record<string, string>,
): Promise<RunResult> {
  const proc = Bun.spawn([side.bin, ...inv.args], {
    cwd,
    env,
    stdin: "pipe",
    stdout: "pipe",
    stderr: "pipe",
    timeout: TIMEOUT_MS,
  })
  const stderrText = new Response(proc.stderr).text()
  const reader = proc.stdout.getReader()
  const decoder = new TextDecoder()
  let buffer = ""
  const responses: string[] = []
  const failures: string[] = []
  const nextLine = async (): Promise<string | undefined> => {
    for (;;) {
      const nl = buffer.indexOf("\n")
      if (nl !== -1) {
        const line = buffer.slice(0, nl)
        buffer = buffer.slice(nl + 1)
        return line
      }
      const { value, done } = await reader.read()
      if (done) return undefined
      buffer += decoder.decode(value, { stream: true })
    }
  }
  try {
    requests: for (const req of inv.mcp ?? []) {
      const { expect, ...request } = req
      const msg = { jsonrpc: "2.0", ...request }
      const invocation =
        req.id === undefined ? req.method : `${req.method} id=${req.id}`
      try {
        proc.stdin.write(JSON.stringify(msg) + "\n")
        await proc.stdin.flush()
      } catch (error) {
        failures.push(
          `${invocation}: could not write request: ${String(error)}`,
        )
        break
      }
      if (req.id === undefined) continue
      for (;;) {
        const line = await nextLine()
        if (line === undefined) {
          failures.push(`${invocation}: EOF before response`)
          break requests
        }
        if (!line.trim()) continue
        const reply = req.method === "tools/list" && side.label === "c"
          ? withCurrentRegistry(line)
          : line
        const parsed = JSON.parse(reply) as {
          id?: number
          error?: unknown
          result?: { isError?: boolean; serverInfo?: { name: string } }
        }
        if (parsed.id === req.id) {
          if (
            parsed.error !== undefined ||
            !parsed.result ||
            parsed.result.isError
          ) {
            failures.push(`${invocation} returned an error`)
            responses.push(line)
            break
          }
          const server = parsed.result.serverInfo
          if (
            req.method === "initialize" &&
            server &&
            [...PROGRAM_NAMES, "mori-graph"].some(
              (name) => server.name === name,
            )
          ) {
            server.name = "<PROGRAM>"
          }
          // The JSON-RPC response is a JSON object. Its property order does not
          // change the result, including tool input schema objects.
          const serialized = JSON.stringify(
            parsed,
            (_key, value: unknown) => {
              if (
                value === null ||
                typeof value !== "object" ||
                Array.isArray(value)
              ) {
                return value
              }
              return Object.fromEntries(
                Object.entries(value).sort(([a], [b]) => a.localeCompare(b)),
              )
            },
            2,
          )
          for (const needle of expect ?? []) {
            if (!serialized.includes(needle)) {
              failures.push(`${invocation} lacks ${JSON.stringify(needle)}`)
            }
          }
          responses.push(serialized)
          break
        }
      }
    }
  } finally {
    try {
      await proc.stdin.end()
    } catch (error) {
      // Keep the request diagnostic when the peer closes before its reply.
      if (failures.length === 0) throw error
    }
  }
  const exitCode = await proc.exited
  return {
    exitCode,
    stdout: responses.join("\n"),
    stderr: await stderrText,
    failures,
  }
}

// JSON text with its insignificant whitespace removed, or the text itself
// when it does not parse.
export function withoutJsonWhitespace(text: string): string {
  try {
    return JSON.stringify(JSON.parse(text))
  } catch {
    return text
  }
}

// Compare file modes, symlink targets and contents without following symlinks.
async function homeTree(
  root: string,
  ctx: NormalizeContext,
  jsonWhitespace: string[] = [],
  checkedFiles: string[] = [],
  relative = "",
): Promise<string[]> {
  const entries: string[] = []
  for (const name of (await readdir(join(root, relative))).sort()) {
    const path = join(relative, name)
    const file = join(root, path)
    const stat = await lstat(file)
    const mode = (stat.mode & 0o7777).toString(8)
    const label = normalize(path, ctx)
    if (stat.isDirectory()) {
      entries.push(`directory ${mode} ${label}`)
      entries.push(
        ...(await homeTree(root, ctx, jsonWhitespace, checkedFiles, path)),
      )
    } else if (stat.isSymbolicLink()) {
      entries.push(
        `symlink ${mode} ${label} ${normalize(await readlink(file), ctx)}`,
      )
    } else if (stat.isFile()) {
      const bytes = await readFile(file)
      let contents: string
      if (checkedFiles.includes(path)) {
        contents = "expected bytes"
      } else
        try {
          let text = new TextDecoder("utf-8", {
            fatal: true,
            ignoreBOM: true,
          }).decode(bytes)
          if (jsonWhitespace.includes(path)) text = withoutJsonWhitespace(text)
          contents = JSON.stringify(normalize(text, ctx))
        } catch {
          contents = `base64:${bytes.toString("base64")}`
        }
      entries.push(`file ${mode} ${label} ${contents}`)
    } else {
      entries.push(`special ${stat.mode.toString(8)} ${label}`)
    }
  }
  return entries
}

async function makeSide(label: string, bin: string, root: string) {
  for (const sub of ["home", "cache", "rt"]) {
    await mkdir(join(root, sub), { recursive: true, mode: 0o700 })
  }
  return { label, bin: resolve(bin), root }
}

function seedBytes(side: Side, entry: SeedEntry): Buffer {
  return Buffer.concat([
    Buffer.from(entry.bytePrefix ?? []),
    Buffer.from((entry.content ?? "").replaceAll(SIDE_TOKEN, side.root)),
  ])
}

async function writeSeed(side: Side, seed: SeedEntry[]): Promise<void> {
  for (const entry of seed) {
    const path = join(side.root, entry.path)
    if (entry.content === undefined && entry.bytePrefix === undefined) {
      await mkdir(path, { recursive: true, mode: entry.mode ?? 0o755 })
      continue
    }
    await mkdir(dirname(path), { recursive: true })
    await writeFile(path, seedBytes(side, entry), {
      mode: entry.mode ?? 0o644,
    })
  }
}

// The process ids a daemon command printed.
export function daemonPids(output: string): number[] {
  return [...output.matchAll(PID)].map((m) => Number(m[0].replace(/\D+/, "")))
}

// True while `pid` runs the executable `bin`. The check on the executable
// keeps a recycled process id from being mistaken for our daemon.
function runsBinary(pid: number, bin: string): boolean {
  const ps = Bun.spawnSync(["ps", "-p", String(pid), "-o", "args="])
  return ps.exitCode === 0 && ps.stdout.toString().trimStart().startsWith(bin)
}

// Waits for the daemons to exit, then kills the ones that did not. Returns
// the process ids it had to kill.
export async function reapDaemons(
  pids: Iterable<number>,
  bin: string,
  waitMs: number,
): Promise<number[]> {
  const killed: number[] = []
  for (const pid of pids) {
    const deadline = Date.now() + waitMs
    while (runsBinary(pid, bin) && Date.now() < deadline) await Bun.sleep(100)
    if (!runsBinary(pid, bin)) continue
    process.kill(pid, "SIGKILL")
    killed.push(pid)
  }
  return killed
}

const DAEMON_EXIT_MS = 15_000

export interface ParityOptions {
  mori: string
  c: string
  fixture: string
  keep?: boolean
  log?: (line: string) => void
  // The command list. Default: `invocations`.
  cases?: typeof invocations
}

export async function runParity(opts: ParityOptions): Promise<Comparison[]> {
  const log = opts.log ?? (() => {})
  // macOS puts tmpdir() under /var/folders/..., about 50 bytes that push the
  // daemon socket past the 104-byte cap, so every daemon-backed case fails.
  const base = process.platform === "darwin" ? "/tmp" : tmpdir()
  // The binaries name projects after the resolved repo path.
  const scratch = await realpath(await mkdtemp(join(base, "mori-bin-")))
  // Scope name to its two sides; "" is the default scope.
  const scopes = new Map<string, Side[]>()
  // Side root to the daemons its commands reported.
  const daemons = new Map<string, Set<number>>()
  const bins = [
    ["c", opts.c],
    ["rs", opts.mori],
  ] as const
  try {
    const repo = join(scratch, "repo")
    await cp(opts.fixture, repo, { recursive: true })
    const path = process.env.PATH ?? "/usr/bin:/bin"
    const results: Comparison[] = []
    for (const inv of (opts.cases ?? invocations)(repo, projectName(repo))) {
      const scope = inv.scope ?? ""
      if (!scopes.has(scope)) {
        // A short numbered directory keeps the runtime socket path short.
        const suffix = scope ? String(scopes.size) : ""
        const sides: Side[] = []
        for (const [label, bin] of bins) {
          sides.push(await makeSide(label, bin, join(scratch, label + suffix)))
        }
        scopes.set(scope, sides)
      }
      const outs: string[] = []
      const failures: string[] = []
      for (const side of scopes.get(scope)!) {
        const reference =
          side.label === "c" ? inv.differs?.reference : undefined
        if (reference === "skip") {
          outs.push("")
          continue
        }
        await writeSeed(side, inv.seed ?? [])
        const env = sideEnv(side, path)
        for (const [key, value] of Object.entries(inv.env ?? {})) {
          env[key] = value.replaceAll(SIDE_TOKEN, side.root)
        }
        const raw = await runOne(side, inv, repo, env)
        const needles = (texts?: string[]) =>
          texts?.map((text) => text.replaceAll(SIDE_TOKEN, side.root))
        const wanted =
          reference ??
          (side.label === "rs" ? (inv.rustExpect ?? inv.expect) : inv.expect)
        const expect = {
          exit: wanted.exit,
          stdout: needles(wanted.stdout),
          stderr: needles(wanted.stderr),
        }
        for (const reason of checkExpectation(raw, expect)) {
          failures.push(`${side.label}: ${reason}`)
        }
        for (const file of wanted.files ?? []) {
          const actual = await readFile(join(side.root, file.path)).catch(
            () => undefined,
          )
          if (!actual?.equals(seedBytes(side, file))) {
            failures.push(
              `${side.label}: ${file.path} does not contain the expected bytes`,
            )
          }
        }
        if (inv.args[0] === "daemon") {
          const known = daemons.get(side.root) ?? new Set()
          for (const pid of daemonPids(raw.stdout)) known.add(pid)
          daemons.set(side.root, known)
        }
        if (inv.reap) {
          const pids = daemons.get(side.root) ?? []
          for (const pid of await reapDaemons(pids, side.bin, DAEMON_EXIT_MS)) {
            failures.push(`${side.label}: daemon ${pid} still ran; killed`)
          }
        }
        const ctx = { bin: side.bin, scratch, sideRoot: side.root }
        const trees: string[] = []
        const referenceFiles = inv.differs?.reference
        // Only omit content when both sides have checked exact expected bytes.
        const checked =
          referenceFiles && referenceFiles !== "skip"
            ? (inv.expect.files ?? [])
                .filter((file) =>
                  referenceFiles.files?.some((ref) => ref.path === file.path),
                )
                .map((file) => file.path)
            : []
        for (const tree of inv.trees ?? ["home"]) {
          trees.push(`--- ${tree}`)
          trees.push(
            ...(await homeTree(
              join(side.root, tree),
              ctx,
              inv.jsonWhitespace,
              checked
                .filter((file) => file.startsWith(tree + "/"))
                .map((file) => file.slice(tree.length + 1)),
            )),
          )
        }
        // The C reference still names the retired install_hooks key, in
        // `config list` and in the known keys of an unknown-key error.
        const text = inv.args[0] === "config" && side.label === "c"
          ? formatResult(raw)
            .replace(/^  install_hooks + = .*\n/m, "")
            .replace(/^(Known keys: .*) install_hooks\b/m, "$1")
          : formatResult(raw)
        const output = inv.rustExpect
          ? []
          : inv.differs?.stdoutOnly
            ? [normalize(formatResult({ ...raw, stdout: "" }), ctx)]
            : inv.differs
              ? []
              : [normalize(text, ctx)]
        outs.push([...output, ...trees].join("\n"))
      }
      const skipped = inv.differs?.reference === "skip"
      const cmp = compare(
        inv.name,
        skipped ? outs[1]! : outs[0]!,
        outs[1]!,
        failures,
      )
      results.push(cmp)
      const status = !cmp.same
        ? "DIFF"
        : failures.length
          ? "FAIL"
          : inv.differs
            ? "differs on purpose"
            : "same"
      log(`${status}  ${inv.name}`)
      if (inv.differs) log(`  ${inv.differs.reason}`)
      if (!cmp.same) log(cmp.diff)
      for (const failure of failures) log(`  ${failure}`)
      if (failures.length) log(outs[0]!)
    }
    return results
  } finally {
    // A run that stopped early must not leave a daemon behind.
    for (const sides of scopes.values()) {
      for (const side of sides) {
        await reapDaemons(daemons.get(side.root) ?? [], side.bin, 0)
      }
    }
    if (opts.keep) log(`kept ${scratch}`)
    else await rm(scratch, { recursive: true, force: true })
  }
}

export function parseArgs(argv: string[], root: string): ParityOptions {
  const opts: Partial<ParityOptions> = {
    fixture: join(root, "tests", "fixtures", "parity-repo"),
  }
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]
    const value = () => {
      const v = argv[++i]
      if (v === undefined) throw new Error(`${arg} needs a value`)
      return v
    }
    if (arg === "--mori") opts.mori = value()
    else if (arg === "--c") opts.c = value()
    else if (arg === "--fixture") opts.fixture = value()
    else if (arg === "--keep") opts.keep = true
    else if (arg === "--only") {
      const text = value()
      opts.cases = (repo, project) =>
        invocations(repo, project).filter((inv) => inv.name.includes(text))
    } else throw new Error(`unknown argument '${arg}'`)
  }
  if (!opts.mori || !opts.c) {
    throw new Error(
      "usage: cli-parity.ts --mori PATH --c PATH [--fixture DIR] [--keep] " +
        "[--only TEXT]",
    )
  }
  return opts as ParityOptions
}

if (import.meta.main) {
  const root = resolve(import.meta.dir, "..")
  try {
    const opts = parseArgs(process.argv.slice(2), root)
    const results = await runParity({ ...opts, log: console.log })
    const failed = results.filter((r) => !passed(r))
    console.log(
      `${results.length - failed.length}/${results.length} invocations ` +
        "match and meet their expectations",
    )
    if (failed.length > 0) process.exitCode = 1
  } catch (error: unknown) {
    console.error(
      `cli-parity: ${error instanceof Error ? error.message : String(error)}`,
    )
    process.exitCode = 2
  }
}
