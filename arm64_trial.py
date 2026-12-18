"""Measure the two ways of scheduling the linked targets for issue #1640."""
import json
import os
import re
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

out = Path(os.environ["RUNNER_TEMP"]) / "trial"
out.mkdir(exist_ok=True)
cargo = ["cargo", "test", "--locked", "--features", "c-backend"]
case = re.compile(r"^test (\S+) \.\.\. (ok|ignored|FAILED)", re.M)
summary = re.compile(r"test result: ok\. (\d+) passed; 0 failed; (\d+) ignored; .*?finished in ([\d.]+)s")


def parallel() -> dict[str, str]:
    subprocess.run(["cargo", "clippy", "--locked", "--all-targets", "--features", "c-backend", "--", "-D", "warnings"], check=True)
    metadata = json.loads(subprocess.check_output(["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"]))
    package, = [p for p in metadata["packages"] if p["name"] == "jiyuu-mori"]
    names = [t["name"] for t in package["targets"] if t["kind"] == ["test"] and t["name"] != "graphql_relink"]
    args = ["--lib", "--bins", "--examples", "--benches"]
    for name in names:
        args += ["--test", name]
    build = subprocess.check_output(cargo + args + ["--no-run", "--message-format=json-render-diagnostics"])
    targets = {}
    for line in build.splitlines():
        item = json.loads(line)
        if item["reason"] == "compiler-artifact" and item["profile"]["test"] and item["executable"]:
            key = item["target"]["name"]
            assert key not in targets, key
            targets[key] = item["executable"]
    assert len(targets) == 24 and set(names) <= targets.keys() and "graphql_relink" not in targets, targets
    # Start the longer targets first. All remaining binaries are still required.
    first = ["linked", "provider_repair", "index_manifest", "closure_plan", "staged_graph_writer", "resolver_acceptance", "go_types_linked", "provider_repair_inbound", "discovery_walk", "go_results", "mixed_extraction", "markdown_extract"]
    order = first + sorted(targets.keys() - set(first))

    def run(name: str) -> str:
        start = time.monotonic()
        proc = subprocess.run([targets[name]], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        (out / (name + ".stderr")).write_text(proc.stderr)
        (out / (name + ".log")).write_text(proc.stdout)
        print(name, proc.returncode, round(time.monotonic()-start, 2), flush=True)
        proc.check_returncode()
        return proc.stdout

    with ThreadPoolExecutor(max_workers=3) as pool:
        results = list(pool.map(run, order))
    return dict(zip(order, results, strict=True))


def main() -> None:
    print("available CPUs", len(os.sched_getaffinity(0)), "Rust threads", os.getenv("RUST_TEST_THREADS","default"), flush=True)
    start = time.monotonic()
    if sys.argv[1] == "serial":
        proc = subprocess.run(["just", "check-linked-rest"], capture_output=True, text=True)
        (out / "serial.log").write_text(proc.stdout)
        (out / "serial.stderr").write_text(proc.stderr)
        print(proc.stderr)
        print(proc.stdout)
        proc.check_returncode()
        names = re.findall(r"^\s*Running (?:unittests )?(\S+) \(",proc.stderr,flags=re.M)
        groups = re.split(r"^running \d+ tests?$",proc.stdout,flags=re.M)[1:]
        results = dict(zip(names, groups, strict=True))
    else:
        results = parallel()
    wall = time.monotonic() - start
    print("check wall", wall, flush=True)
    assert len(results)==24, list(results)
    rows = []
    for name, text in results.items():
        (p, k, seconds), = summary.findall(text)
        cases = sorted(case.findall(text))
        assert len(cases)==int(p)+int(k), name
        rows.append(dict(target=name,seconds=float(seconds),cases=cases))
    assert sum(len(r["cases"]) for r in rows)==434
    (out/"results.jsonl").write_text("".join(json.dumps(r)+"\n" for r in rows))


if __name__ == "__main__":
    main()
