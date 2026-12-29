import { expect, test } from "bun:test"
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"

const workflow = Bun.YAML.parse(
  await Bun.file(".github/workflows/ci-test.yaml").text(),
) as any

async function runStep(script: string, env: Record<string, string>, cwd = ".") {
  const dir = await mkdtemp(join(tmpdir(), "herdr-jiyuu-ci-"))
  try {
    const output = join(dir, "output")
    const result = Bun.spawnSync(["bash", "-c", script], {
      cwd,
      env: {
        ...process.env,
        ...env,
        GITHUB_OUTPUT: output,
      },
      stdout: "pipe",
      stderr: "pipe",
    })
    return {
      code: result.exitCode,
      output: await readFile(output, "utf8").catch(() => ""),
    }
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
}

test("a passing main push tags and releases only a new herdr-jiyuu version", async () => {
  const job = workflow.jobs["tag-herdr-jiyuu"]
  expect(job.needs).toEqual(["herdr-jiyuu", "herdr-jiyuu-package"])
  expect(job.if).toBe("github.ref == 'refs/heads/main'")
  const { version } = (
    Bun.TOML.parse(await Bun.file("herdr-jiyuu/Cargo.toml").text()) as any
  ).package
  const tag = `herdr-jiyuu/v${version}`
  const bin = await mkdtemp(join(tmpdir(), "tag-jiyuu-"))
  const log = join(bin, "log")
  try {
    await writeFile(
      join(bin, "gh"),
      '#!/bin/sh\ncase "$*" in *matching-refs*) printf "%s" "$REFS"; exit "$LOOKUP";; esac\necho "$*" >> "$LOG"\n',
      { mode: 0o755 },
    )
    const run = async (refs: string, lookup = "0") => {
      await writeFile(log, "")
      const { code } = await runStep(job.steps[1].run, {
        PATH: `${bin}:${process.env.PATH}`,
        GH_REPO: "o/r",
        GITHUB_SHA: "abc",
        LOG: log,
        REFS: refs,
        LOOKUP: lookup,
      })
      return [code, await readFile(log, "utf8")]
    }
    const released =
      `api repos/o/r/git/refs -f ref=refs/tags/${tag} -f sha=abc --silent\n` +
      `workflow run herdr-jiyuu-release.yml --ref ${tag}\n`
    expect(await run("")).toEqual([0, released])
    // A longer version shares the prefix that GitHub matches.
    expect(await run(`refs/tags/${tag}0\n`)).toEqual([0, released])
    expect(await run(`refs/tags/${tag}\n`)).toEqual([0, ""])
    expect(await run("", "1")).toEqual([1, ""])
  } finally {
    await rm(bin, { recursive: true, force: true })
  }
})

test("a Herdr Jiyuu release retry accepts only output from the same commit", async () => {
  const release = Bun.YAML.parse(
    await Bun.file(".github/workflows/herdr-jiyuu-release.yml").text(),
  ) as any
  const publish = release.jobs.publish.steps.at(-1).run
  const registry = release.jobs.crate.steps.find((step: any) => step.id === "registry").run
  const dir = await mkdtemp(join(tmpdir(), "jiyuu-retry-"))
  const log = join(dir, "log")
  const sh = (script: string) => Bun.spawnSync(["bash", "-ec", script], { cwd: dir })
  try {
    sh(`mkdir assets herdr-jiyuu-9.9.9
      echo '{"git":{"sha1":"abc","dirty":true}}' > herdr-jiyuu-9.9.9/.cargo_vcs_info.json
      tar -czf dirty herdr-jiyuu-9.9.9
      echo '{"git":{"sha1":"abc"}}' > herdr-jiyuu-9.9.9/.cargo_vcs_info.json
      tar -czf crate herdr-jiyuu-9.9.9
      cd assets; echo one > a.tar.gz; sha256sum a.tar.gz > SHA256SUMS`)
    const stubs = {
      git: 'printf "abc\\t%s\\n" "$4"',
      curl: 'while [ "$1" != -o ]; do shift; done; cp "$CRATE" "$2"; printf "%s" "$STATUS"',
      gh: 'case "$*" in *PATCH*) echo patch >> "$LOG";; *slurp*) echo "[[$RELEASE]]";; *) echo "$RELEASE";; esac',
    }
    for (const [name, script] of Object.entries(stubs)) {
      await writeFile(join(dir, name), `#!/bin/sh\n${script}\n`, { mode: 0o755 })
    }
    const env = {
      PATH: `${dir}:${process.env.PATH}`,
      LC_ALL: "C",
      LOG: log,
      CRATE: join(dir, "crate"),
      GH_REPO: "o/r",
      RELEASE_TAG: "herdr-jiyuu/v9.9.9",
      GITHUB_REF_NAME: "herdr-jiyuu/v9.9.9",
      SOURCE_SHA: "abc",
    }
    const crate = async (STATUS: string, SOURCE_SHA = "abc", file = "crate") => {
      const { code, output } = await runStep(registry, {
        ...env,
        STATUS,
        SOURCE_SHA,
        CRATE: join(dir, file),
      })
      return [code, output]
    }
    expect(await crate("404")).toEqual([0, ""])
    expect(await crate("200")).toEqual([0, "published=true\n"])
    expect(await crate("200", "def")).toEqual([1, ""])
    expect(await crate("200", "abc", "dirty")).toEqual([1, ""])
    expect(await crate("503")).toEqual([1, ""])

    const digest = (file: string) =>
      sh(`sha256sum assets/${file}`).stdout.toString().split(" ")[0]
    const github = async (draft: boolean, archive = digest("a.tar.gz")) => {
      await writeFile(log, "")
      const RELEASE = JSON.stringify({
        id: 1,
        draft,
        tag_name: env.RELEASE_TAG,
        body: "Built from [jiyuu commit abc](https://github.com/o/r/commit/abc).",
        assets: [
          { name: "a.tar.gz", digest: `sha256:${archive}` },
          { name: "SHA256SUMS", digest: `sha256:${digest("SHA256SUMS")}` },
        ],
      })
      const { code } = await runStep(publish, { ...env, RELEASE }, join(dir, "assets"))
      return [code, await readFile(log, "utf8")]
    }
    expect(await github(true)).toEqual([0, "patch\n"])
    expect(await github(false)).toEqual([0, ""])
    expect(await github(false, "other")).toEqual([1, ""])
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})
