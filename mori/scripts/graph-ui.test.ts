import { expect, test } from "bun:test"
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"

import { assetsC, byteArrayC, contentType, distFiles, embed, mangle } from "./graph-ui"

function dist(files: Record<string, string>): string {
  const dir = mkdtempSync(join(tmpdir(), "graph-ui-test-"))
  for (const [rel, text] of Object.entries(files)) {
    mkdirSync(join(dir, rel, ".."), { recursive: true })
    writeFileSync(join(dir, rel), text)
  }
  return dir
}

test("mangle matches the symbol stem ld derives from a path", () => {
  expect(mangle("assets/index-B3x_9.js")).toBe("assets_index_B3x_9_js")
})

test("contentType falls back to octet-stream", () => {
  expect(contentType("assets/a.js")).toBe("application/javascript")
  expect(contentType("assets/a.js.map")).toBe("application/json")
  expect(contentType("model.onnx")).toBe("application/octet-stream")
})

test("distFiles lists nested files in order and rejects symbol collisions", () => {
  const dir = dist({ "index.html": "", "assets/b.js": "", "assets/a.css": "" })
  expect(distFiles(dir)).toEqual(["assets/a.css", "assets/b.js", "index.html"])
  rmSync(dir, { recursive: true })

  const clash = dist({ "a-b.js": "", "a_b.js": "" })
  expect(() => distFiles(clash)).toThrow("map to the same symbol")
  rmSync(clash, { recursive: true })

  const empty = dist({})
  expect(() => distFiles(empty)).toThrow("no files found")
  rmSync(empty, { recursive: true })
})

test("assetsC declares the symbols each platform's objects define", () => {
  const linux = assetsC(["index.html", "assets/a.js"], true)
  expect(linux).toContain("extern const unsigned char _binary_assets_a_js_start[];")
  expect(linux).toContain('{"/assets/a.js", _binary_assets_a_js_start, 0, "application/javascript"},')
  expect(linux).toContain("files[1].size = (unsigned int)(_binary_assets_a_js_end - _binary_assets_a_js_start);")
  expect(linux).toContain("const int CBM_EMBEDDED_FILE_COUNT = 2;")

  const other = assetsC(["index.html"], false)
  expect(other).toContain("extern const unsigned int _binary_index_html_size;")
  expect(other).toContain('{"/index.html", _binary_index_html_data, 0, "text/html"},')
  expect(other).toContain("files[0].size = _binary_index_html_size;")
})

test("byteArrayC holds every byte", () => {
  const c = byteArrayC("a.bin", new Uint8Array([0, 255, 16]))
  expect(c).toContain("const unsigned char _binary_a_bin_data[] = {\n  0x00, 0xff, 0x10,\n};")
  expect(c).toContain("const unsigned int _binary_a_bin_size = sizeof(_binary_a_bin_data);")
})

// Compiles real objects with the host toolchain and links them against the
// generated table, for both object flavors where the host supports them.
for (const linux of process.platform === "linux" ? [true, false] : [false]) {
  test(`embed output links and serves the bytes (${linux ? "ld binary" : "byte array"} objects)`, () => {
    const dir = dist({ "index.html": "<p>hi</p>", "assets/a.js": "let a = 1" })
    const out = join(dir, "..", `${dir.split("/").pop()}-out`)
    mkdirSync(join(out, "ui"), { recursive: true })
    // A stale object from an earlier build must not survive.
    mkdirSync(join(out, "embedded"))
    writeFileSync(join(out, "embedded/embed_old.o"), "")

    const files = embed(dir, join(out, "embedded"), linux)
    expect(files).toEqual(["assets/a.js", "index.html"])
    // The table is written beside its objects, so a build directory holds a matching pair.
    const written = readdirSync(join(out, "embedded")).sort()
    expect(written).toEqual(["embed_assets_a_js.o", "embed_index_html.o", "embedded_assets.c"])
    const objects = written.filter((name) => name.endsWith(".o"))

    writeFileSync(
      join(out, "ui/embedded_assets.h"),
      readFileSync(join(import.meta.dir, "../src/ui/embedded_assets.h")),
    )
    writeFileSync(
      join(out, "main.c"),
      [
        '#include "ui/embedded_assets.h"',
        "#include <stdio.h>",
        "int main(void) {",
        '    const cbm_embedded_file_t *f = cbm_embedded_lookup("/assets/a.js");',
        "    if (!f || cbm_embedded_lookup(\"/missing\")) return 1;",
        '    printf("%d %.*s %s", CBM_EMBEDDED_FILE_COUNT, (int)f->size, (const char *)f->data, f->content_type);',
        "    return 0;",
        "}",
      ].join("\n"),
    )
    const cc = Bun.spawnSync(
      ["cc", "-I", out, "-o", join(out, "probe"), join(out, "main.c"), join(out, "embedded/embedded_assets.c"),
        ...objects.map((o) => join(out, "embedded", o))],
      { stderr: "pipe" },
    )
    expect(cc.stderr.toString()).toBe("")
    const probe = Bun.spawnSync([join(out, "probe")])
    expect(probe.stdout.toString()).toBe("2 let a = 1 application/javascript")

    rmSync(dir, { recursive: true })
    rmSync(out, { recursive: true })
  })
}

test("embedding a second build directory leaves the first one's table and objects paired", () => {
  const linux = process.platform === "linux"
  const older = dist({ "index.html": "<p>old</p>", "assets/old.js": "1" })
  const newer = dist({ "index.html": "<p>new</p>" })
  const a = join(older, "..", `${older.split("/").pop()}-a`)
  const b = join(newer, "..", `${newer.split("/").pop()}-b`)

  embed(older, a, linux)
  embed(newer, b, linux)

  // The table in A still lists the asset its own objects hold.
  expect(readFileSync(join(a, "embedded_assets.c"), "utf8")).toContain('"/assets/old.js"')
  expect(readdirSync(a)).toContain("embed_assets_old_js.o")
  expect(readFileSync(join(b, "embedded_assets.c"), "utf8")).not.toContain("old.js")
  for (const dir of [older, newer, a, b]) rmSync(dir, { recursive: true })
})
