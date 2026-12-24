"""Generate the Linux x64 suite map from a clean main checkout at repo root."""

import argparse
import hashlib
import json
import platform
import subprocess
import time
from collections import defaultdict
from pathlib import Path

MAP = "mori/scripts/ci/mori_ci_map.json"


def fingerprint(repo: Path, revision: str) -> str:
    # A map commit changes its own SHA. Compare the base's build inputs instead.
    tree = subprocess.check_output(
        [
            "git",
            "--no-replace-objects",
            "-C",
            str(repo),
            "ls-tree",
            "-rz",
            revision,
            "--",
            "mori",
            "Cargo.lock",
            "Cargo.toml",
            ".cargo",
            "justfile",
            ".github/workflows/ci-test.yaml",
            "rust-toolchain.toml",
        ]
    )
    return hashlib.sha256(
        b"\0".join(
            row
            for row in tree.split(b"\0")
            if row
            and row.split(b"\t", 1)[1].decode()
            not in {
                MAP,
                "mori/scripts/ci/mori_ci_shadow.py",
                "mori/scripts/ci/mori_ci_shadow_test.py",
            }
        )
    ).hexdigest()


def native_members(symbols: str, suites: list[str]) -> dict[str, list[str]]:
    definitions: dict[str, set[str]] = defaultdict(set)
    references: dict[str, set[str]] = defaultdict(set)
    for line in symbols.splitlines():
        obj, symbol, kind, *_ = line.split()
        # A Rust entry point can call back into C from another archive member.
        if "/libjiyuu_mori.a[" in obj:
            source = "libjiyuu_mori.a"
        else:
            source = "mori/" + str(
                Path(obj.removesuffix(":"))
                .relative_to("build/c/test-obj")
                .with_suffix(".c")
            )
        if kind in {"U", "w", "v"}:
            # main dispatches the selected suite. Its other dependencies
            # (including subprocess roles) belong to every suite.
            if source != "mori/tests/test_main.c" or not symbol.startswith("suite_"):
                references[source].add(symbol)
        else:
            definitions[symbol].add(source)

    members: dict[str, list[str]] = defaultdict(list)
    for suite in sorted(suites):
        roots = definitions["suite_" + suite]
        if len(roots) != 1 or len(definitions["main"]) != 1:
            raise ValueError(f"missing or ambiguous runner or suite {suite}")
        pending = roots | definitions["main"]
        seen: set[str] = set()
        while pending:
            source = pending.pop()
            seen.add(source)
            if source != "libjiyuu_mori.a":
                members[source].append(suite)
            for symbol in references[source]:
                pending.update(definitions[symbol] - seen)
    return {path: names for path, names in members.items() if len(names) < len(suites)}


def build_native(suites: list[str], *, reuse: bool = False) -> dict[str, list[str]]:
    # Ask Make for the exact link inputs, excluding stale files in the build dir.
    inputs = "$(TEST_RUNNER_OBJS) $(NATIVE_ENGINE_TEST_ARCHIVE)"
    prerequisites = "" if reuse else inputs
    objects = subprocess.check_output(
        [
            "make",
            "-s",
            "-j3",
            "CARGO_BUILD_JOBS=1",
            "-f",
            "Makefile.cbm",
            "-f",
            "-",
            "suite-map",
        ],
        input=f"suite-map: {prerequisites}\n\t@printf '%s\\n' {inputs}\n",
        cwd="mori",
        text=True,
    ).splitlines()
    symbols = subprocess.check_output(
        ["nm", "-A", "-g", "-P", *objects], cwd="mori", text=True
    )
    if "/libjiyuu_mori.a[" not in symbols:
        raise ValueError("missing native engine archive symbols")
    return native_members(symbols, suites)


def rust_targets() -> dict[str, str]:
    messages = subprocess.check_output(
        [
            "cargo",
            "test",
            "-j3",
            "--locked",
            "-p",
            "jiyuu-mori",
            "--tests",
            "--no-run",
            "--message-format=json-render-diagnostics",
        ],
        text=True,
    )
    targets = {}
    for line in messages.splitlines():
        message = json.loads(line)
        if message.get("executable") and message["target"]["kind"] == ["test"]:
            target = message["target"]
            source = Path(target["src_path"]).relative_to(Path.cwd())
            targets[str(source)] = target["name"]
    if not targets:
        raise ValueError("no Rust test binaries")
    return targets


def cargo_test_roots() -> dict[str, str]:
    metadata = json.loads(
        subprocess.check_output(
            ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"]
        )
    )
    return {
        str(Path(target["src_path"]).relative_to(Path.cwd())): target["name"]
        for package in metadata["packages"]
        if package["name"] == "jiyuu-mori"
        for target in package["targets"]
        if target["kind"] == ["test"]
    }


def verify_map(saved: dict, generated: dict) -> None:
    for field, expected in generated.items():
        if saved.get(field) != expected:
            raise SystemExit(
                f"{MAP}: {field} differs from the build. Regenerate the suite map."
            )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--check", action="store_true", help="verify against existing runner objects"
    )
    args = parser.parse_args()
    if (platform.system(), platform.machine()) != ("Linux", "x86_64"):
        raise SystemExit("generate on Linux x86_64")
    inputs = fingerprint(Path("."), "HEAD")
    if args.check:
        if not Path(MAP).exists():
            print("No committed suite map. Full CI applies.")
            return
        saved = json.loads(Path(MAP).read_text())
        if saved.get("inputs") != inputs:
            print(
                "Map inputs differ from this checkout. This map cannot narrow its children."
            )
            return
    else:
        subprocess.run(
            ["git", "diff", "--quiet", "HEAD", "--", ".", ":!" + MAP], check=True
        )
    suites = subprocess.check_output(
        ["just", "--justfile", "mori/justfile", "--evaluate", "default_suites"],
        text=True,
    ).split()
    result = {
        "schema": 1,
        "inputs": inputs,
        "baseline": sorted(suites),
        "native": build_native(suites, reuse=args.check),
        "rust": cargo_test_roots() if args.check else rust_targets(),
        "docs": subprocess.check_output(
            ["git", "ls-files", "mori/docs/*.md", "mori/README.md"], text=True
        ).splitlines(),
    }
    if args.check:
        verify_map(saved, result)
        print("Committed suite map matches the build.")
        return
    result["observed"] = int(time.time())
    Path(MAP).write_text(json.dumps(result, sort_keys=True, indent=2) + "\n")


if __name__ == "__main__":
    main()
