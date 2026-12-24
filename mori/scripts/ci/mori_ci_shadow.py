"""Compare a proposed focused suite list with the existing native CI run."""

import argparse
import json
import os
import re
import subprocess
import time
from pathlib import Path
from typing import NamedTuple

from mori_ci_map import MAP, fingerprint

SHA = re.compile(r"[0-9a-f]{40}")
SUITE = re.compile(r"^=== ([a-z_][a-z0-9_]*) ===$")
TOTALS = re.compile(r"\s*(\d+) passed(?:, (\d+) failed)?(?:, (\d+) skipped)?\s*")
FAILURE = re.compile(r"\bFAIL\s+\S+:\d+:")
PARALLEL_RESULT = re.compile(
    r"  ([a-z_][a-z0-9_]*)(?:@([1-9]\d*)-([1-9]\d*))? rc=(-?\d+) pass=(\d+) fail=(\d+) skip=(\d+) secs=\d+"
)
PARALLEL_TOTALS = re.compile(
    r"\s*(\d+) passed, (\d+) failed, (\d+) skipped  "
    r"\(\d+ selected suites, \d+ jobs; selection [0-9a-f]{64}\)"
)


class Selection(NamedTuple):
    suites: frozenset[str]
    reason: str
    rust: frozenset[str] | None = None  # None means all Rust groups.


class Observation(NamedTuple):
    seen: set[str]
    failed: list[str]
    totals: tuple[int, int, int] | None


class SuiteMap(NamedTuple):
    native: dict[str, list[str]]
    rust: dict[str, str]
    docs: list[str]


def load_map(repo: Path, base: str, baseline: frozenset[str]) -> SuiteMap | None:
    try:
        data = json.loads(git(repo, "show", f"{base}:{MAP}"))
        if (
            data["schema"] != 1
            or not 0 <= time.time() - data["observed"] <= 7 * 86400
            or data["inputs"] != fingerprint(repo, base)
            or data["baseline"] != sorted(baseline)
            or not isinstance(data["native"], dict)
            or not isinstance(data["rust"], dict)
            or not isinstance(data["docs"], list)
        ):
            return None
        return SuiteMap(data["native"], data["rust"], data["docs"])
    except (
        OSError,
        subprocess.CalledProcessError,
        KeyError,
        TypeError,
        ValueError,
        OverflowError,
    ):
        return None


def select(
    diff: bytes, baseline: frozenset[str], mapping: SuiteMap | None
) -> Selection:
    if mapping is None:
        return Selection(baseline, "missing, stale or incompatible map")
    fields = diff.split(b"\0")
    if not diff or fields[-1] or len(fields) % 2 != 1:
        return Selection(baseline, "empty or malformed diff")
    selected: set[str] = set()
    rust: set[str] = set()
    for status, raw in zip(fields[0:-1:2], fields[1:-1:2], strict=True):
        path = os.fsdecode(raw)
        if status != b"M":
            return Selection(baseline, "change is not an in-place edit")
        if (
            path in mapping.docs
            and path.endswith(".md")
            and (path.startswith("mori/docs/") or path == "mori/README.md")
        ):
            continue
        if (
            path.startswith(("mori/src/", "mori/tests/"))
            and path.endswith(".c")
            and path != "mori/tests/test_main.c"
        ):
            suites = mapping.native.get(path)
            if (
                isinstance(suites, list)
                and suites
                and all(isinstance(name, str) and name in baseline for name in suites)
            ):
                selected.update(suites)
                continue
        target = mapping.rust.get(path)
        if (
            isinstance(target, str)
            and re.fullmatch(r"[a-z_][a-z0-9_]*", target)
            and path == f"mori/jiyuu-mori/tests/{target}.rs"
        ):
            rust.add(target)
            continue
        return Selection(baseline, "unmapped or protected file")
    if not selected and not rust:
        return Selection(baseline, "no mapped implementation or test")
    # Native objects can also affect linked Rust and the GraphQL fixtures.
    return Selection(
        frozenset(selected), "mapped edits", None if selected else frozenset(rust)
    )


def observe_parallel(log: str) -> Observation:
    failed: list[str] = []
    passed = failures = skipped = 0
    totals = None
    pieces: dict[str, tuple[int, set[int]]] = {}
    invalid = False
    for line in log.splitlines():
        # The scheduler indents each result once. Its slowest-suite table
        # and failed-suite recap repeat those rows without indentation.
        if result := PARALLEL_RESULT.fullmatch(line):
            suite = result[1]
            index, count = int(result[2] or 1), int(result[3] or 1)
            rc, p, f, k = map(int, result.groups()[3:])
            expected, indices = pieces.setdefault(suite, (count, set()))
            invalid |= index > count or index in indices or expected != count
            indices.add(index)
            passed += p
            failures += f
            skipped += k
            # Crashes have a nonzero return code but may have no failed test.
            failed.extend([suite] * max(f, int(rc != 0)))
        if counts := PARALLEL_TOTALS.fullmatch(line):
            totals = (int(counts[1]), int(counts[2]), int(counts[3]))
    incomplete = any(len(indices) != n for n, indices in pieces.values())
    if invalid or incomplete or totals != (passed, failures, skipped):
        totals = None
    return Observation(set(pieces), failed, totals)


def observe(log: str, baseline: frozenset[str]) -> Observation:
    if any(line.startswith("=== parallel test run:") for line in log.splitlines()):
        return observe_parallel(log)
    seen: set[str] = set()
    failed: list[str] = []
    totals = None
    suite = ""
    for line in log.splitlines():
        if header := SUITE.fullmatch(line):
            candidate = header[1]
            if candidate in baseline:
                suite = candidate
                seen.add(suite)
        if suite and FAILURE.search(line):
            failed.append(suite)
        if counts := TOTALS.fullmatch(line):
            totals = (int(counts[1]), int(counts[2] or 0), int(counts[3] or 0))
    return Observation(seen, failed, totals)


def git(repo: Path, *args: str) -> bytes:
    return subprocess.run(
        ["git", "--no-replace-objects", "-C", str(repo), *args],
        check=True,
        capture_output=True,
    ).stdout


def exact_diff(repo: Path, base: str, head: str, tested: str) -> bytes | None:
    if not all(SHA.fullmatch(sha) for sha in (base, head, tested)):
        return None
    try:
        if git(repo, "rev-list", "--parents", "-n", "1", "HEAD").split() != [
            sha.encode() for sha in (tested, base, head)
        ]:
            return None
        return git(repo, "diff", "--name-status", "-z", "--no-renames", base, tested)
    except (OSError, subprocess.CalledProcessError):
        return None


def plan(args: argparse.Namespace, baseline: frozenset[str]) -> Selection:
    if args.arch != "x64" or os.environ.get("GITHUB_EVENT_NAME") != "pull_request":
        return Selection(baseline, "outside Linux x64 PR CI")
    try:
        event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
        labels = event["pull_request"]["labels"]
        if not isinstance(labels, list) or any(
            not isinstance(label["name"], str) or label["name"].lower() == "full-ci"
            for label in labels
        ):
            return Selection(baseline, "full-ci or invalid labels")
    except (OSError, KeyError, TypeError, ValueError):
        return Selection(baseline, "PR labels unavailable")
    diff = exact_diff(args.repo, args.base, args.head, args.tested)
    if diff is None:
        return Selection(baseline, "verified PR merge parents unavailable")
    return select(diff, baseline, load_map(args.repo, args.base, baseline))


def report(args: argparse.Namespace) -> dict[str, object]:
    baseline = frozenset(args.baseline_suites.split())
    selection = plan(args, baseline)
    omitted = baseline - selection.suites
    result = {
        "schema": 2,
        "architecture": args.arch,
        "base": args.base or None,
        "head": args.head or None,
        "tested_commit": args.tested,
        "selection": "focused" if omitted or selection.rust is not None else "full",
        "reason": selection.reason,
        "baseline_suites": sorted(baseline),
        "selected_suites": sorted(selection.suites),
        "selected_rust_targets": sorted(selection.rust)
        if selection.rust is not None
        else "all",
        "omitted_suites": sorted(omitted),
    }
    if args.plan_only:
        return result
    baseline_run = observe(args.log.read_text(errors="replace"), baseline)
    complete = (
        baseline_run.seen == baseline
        and baseline_run.totals is not None
        and sum(baseline_run.totals) > 0
        and baseline_run.totals[1] == len(baseline_run.failed)
        and (baseline_run.totals[1] == 0) == (args.outcome == "success")
    )
    return {
        **result,
        "baseline_outcome": args.outcome,
        "observed_suites": sorted(baseline_run.seen),
        "baseline_totals": (
            dict(zip(("passed", "failed", "skipped"), baseline_run.totals, strict=True))
            if baseline_run.totals is not None
            else None
        ),
        "comparison_complete": complete,
        "omitted_failure_suites": sorted(omitted & set(baseline_run.failed)),
    }


def job_outputs(result: dict) -> str:
    # Empty outputs keep every job on its normal full path.
    if result["selection"] != "focused":
        return ""
    rust = result["selected_rust_targets"]
    if rust == "all":
        return "native=" + " ".join(result["selected_suites"]) + "\n"
    # GraphQL has its own shard. The stub only builds without c-backend.
    rest = [name for name in rust if name not in {"graphql_relink", "stub"}]
    return (
        "native=none\n"
        f"rust={' '.join(rust)}\n"
        f"rest={' '.join(rest) or 'none'}\n"
        f"graphql={'run' if 'graphql_relink' in rust else 'none'}\n"
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, default=Path("."))
    parser.add_argument("--base", default="")
    parser.add_argument("--head", default="")
    parser.add_argument("--tested", required=True)
    parser.add_argument("--arch", required=True)
    parser.add_argument(
        "--plan-only", action="store_true", help="emit selection before running tests"
    )
    parser.add_argument("--log", type=Path)
    parser.add_argument("--baseline-suites", required=True)
    parser.add_argument("--outcome", choices=("success", "failure"))
    args = parser.parse_args()
    if not args.plan_only and (args.log is None or args.outcome is None):
        parser.error("shadow reporting requires --log and --outcome")
    decision = report(args)
    result = json.dumps(decision, indent=2, sort_keys=True)
    print(result)
    if args.plan_only:
        if outputs := os.environ.get("GITHUB_OUTPUT"):
            with Path(outputs).open("a", encoding="utf-8") as output:
                output.write(job_outputs(decision))
        return
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with Path(summary).open("a", encoding="utf-8") as output:
            output.write(
                "### Mori native suite selection (report only)\n\n"
                "The existing suite run supplies all results below.\n\n"
                f"```json\n{result}\n```\n"
            )


if __name__ == "__main__":
    main()
