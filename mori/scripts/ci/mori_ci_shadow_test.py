import argparse
import json
import subprocess
import time

import pytest
from mori_ci_map import MAP, fingerprint
from mori_ci_shadow import (
    SuiteMap,
    exact_diff,
    job_outputs,
    load_map,
    observe,
    report,
    select,
)

BASELINE = frozenset(
    {"edge_types_probe", "pipeline", "pipeline_frozen", "doclinks", "httpd"}
)
OPERATOR = b"mori/tests/test_operator.c"
SEMANTIC = b"mori/tests/test_semantic_edges.c"


PIPELINE = ["edge_types_probe", "pipeline", "pipeline_frozen"]
MAPPING = SuiteMap(
    {OPERATOR.decode(): PIPELINE, SEMANTIC.decode(): [*PIPELINE, "doclinks"]},
    {"mori/jiyuu-mori/tests/linked.rs": "linked"},
    ["mori/README.md"],
)


def test_known_leaf_paths_combine_their_suites():
    selection = select(
        b"M\0" + OPERATOR + b"\0M\0" + SEMANTIC + b"\0", BASELINE, MAPPING
    )
    assert selection.suites == BASELINE - {"httpd"}


@pytest.mark.parametrize(
    "diff",
    [
        b"",
        b"M\0" + OPERATOR,
        b"A\0" + OPERATOR + b"\0",
        b"D\0" + OPERATOR + b"\0",
        b"M\0" + OPERATOR + b"\0M\0mori/Makefile.cbm\0",
        b"M\0mori/src/pipeline/pipeline_internal.h\0",
        b"M\0Cargo.lock\0",
        b"M\0mori/internal/cbm/extract_defs.c\0",
        b"M\0mori/tests/test_main.c\0",
    ],
)
def test_unqualified_diff_runs_baseline(diff):
    assert select(diff, BASELINE, MAPPING).suites == BASELINE


def test_rule_cannot_name_a_suite_outside_the_baseline():
    baseline = BASELINE - {"pipeline_frozen"}
    assert select(b"M\0" + OPERATOR + b"\0", baseline, MAPPING).suites == baseline


@pytest.fixture
def merge_checkout(tmp_path, monkeypatch):
    def git(*args):
        return subprocess.run(
            ["git", "-C", str(tmp_path), *args],
            check=True,
            capture_output=True,
            text=True,
        ).stdout.strip()

    git("init", "-b", "main")
    git("config", "user.name", "Shadow fixture")
    git("config", "user.email", "shadow@example.invalid")
    source = tmp_path / OPERATOR.decode()
    source.parent.mkdir(parents=True)
    source.write_text("original\n")
    git("add", ".")
    git("commit", "-m", "base")
    base = git("rev-parse", "HEAD")
    mapping = tmp_path / MAP
    mapping.parent.mkdir(parents=True)
    mapping.write_text(
        json.dumps(
            dict(
                schema=1,
                inputs=fingerprint(tmp_path, base),
                observed=int(time.time()),
                baseline=sorted(BASELINE),
                **MAPPING._asdict(),
            )
        )
    )
    git("add", MAP)
    git("commit", "-m", "map")
    base = git("rev-parse", "HEAD")
    event = tmp_path / "event.json"
    event.write_text(json.dumps({"pull_request": {"labels": []}}))
    monkeypatch.setenv("GITHUB_EVENT_NAME", "pull_request")
    monkeypatch.setenv("GITHUB_EVENT_PATH", str(event))
    git("switch", "-c", "candidate")
    source.write_text("candidate\n")
    git("commit", "-am", "candidate")
    head = git("rev-parse", "HEAD")
    git("switch", "main")
    git("merge", "--no-ff", "candidate", "-m", "merge fixture")
    return tmp_path, base, head, git("rev-parse", "HEAD")


def test_exact_ci_merge_parents(merge_checkout):
    repo, base, head, tested = merge_checkout
    assert exact_diff(repo, base, head, tested) == b"M\0" + OPERATOR + b"\0"
    assert exact_diff(repo, head, base, tested) is None
    assert exact_diff(repo, base, head, head) is None


def test_hosted_checkout_depth_provides_verified_parents(merge_checkout, tmp_path):
    repo, base, head, tested = merge_checkout
    checkout = tmp_path / "checkout"
    subprocess.run(
        ["git", "clone", "--depth", "2", repo.as_uri(), str(checkout)],
        check=True,
        capture_output=True,
    )
    assert exact_diff(checkout, base, head, tested) == b"M\0" + OPERATOR + b"\0"


def test_detects_failure_outside_focused_subset(merge_checkout, tmp_path):
    repo, base, head, tested = merge_checkout
    log = tmp_path / "baseline.log"
    log.write_text(
        "=== edge_types_probe ===\n  test_a PASS\n"
        "=== pipeline ===\n  test_b PASS\n"
        "=== pipeline_frozen ===\n  test_c PASS\n"
        "=== doclinks ===\n  test_d PASS\n"
        "=== httpd ===\n  test_e FAIL tests/test_httpd.c:12: failed\n"
        "  4 passed, 1 failed\n"
    )
    args = argparse.Namespace(
        plan_only=False,
        repo=repo,
        base=base,
        head=head,
        tested=tested,
        arch="x64",
        log=log,
        outcome="failure",
        baseline_suites=" ".join(BASELINE),
    )
    result = report(args)
    assert result["selected_suites"] == sorted(BASELINE - {"doclinks", "httpd"})
    assert result["omitted_failure_suites"] == ["httpd"]
    assert result["comparison_complete"] is True
    log.write_text("could not link candidate\n")
    assert report(args)["comparison_complete"] is False
    args.plan_only = True
    assert report(args)["selected_suites"] == result["selected_suites"]
    assert (
        job_outputs(report(args))
        == "native=edge_types_probe pipeline pipeline_frozen\n"
    )
    (repo / "event.json").write_text('{"pull_request":{"labels":[{"name":"full-ci"}]}}')
    assert report(args)["selection"] == "full"
    assert job_outputs(report(args)) == ""
    (repo / "event.json").unlink()
    assert report(args)["selection"] == "full"


@pytest.mark.parametrize(
    "rc, failures, expected",
    [(0, 0, []), (1, 2, ["httpd", "httpd"]), (124, 0, ["httpd"])],
)
def test_parallel_results(rc, failures, expected):
    row = f"httpd rc={rc} pass=15 fail={failures} skip=2 secs=5"
    log = (
        "=== parallel test run: 2 of 2 suites (shard 1/1, 1 serial-tail), 4 jobs ===\n"
        "  doclinks rc=0 pass=3813 fail=0 skip=0 secs=1\n"
        f"  {row}\n"
        f"── 8 slowest suites ──\n{row}\n{row}\n"
        f"  3828 passed, {failures} failed, 2 skipped  (2 selected suites, 4 jobs; selection {'a' * 64})\n"
    )
    observed = observe(log, frozenset({"httpd", "doclinks"}))
    assert observed.seen == {"httpd", "doclinks"}
    assert observed.failed == expected
    assert observed.totals == (3828, failures, 2)
    # A repetition in the actual scheduler stream or a missing result makes
    # the comparison incomplete even if a summary was printed.
    assert (
        observe(log.replace(f"  {row}\n", f"  {row}\n  {row}\n"), BASELINE).totals
        is None
    )
    assert observe(log.replace(f"  {row}\n", ""), BASELINE).totals is None


def test_parallel_shard_union():
    log = (
        "=== parallel test run: 1 of 1 suites\n"
        "  pipeline@1-2 rc=0 pass=3 fail=0 skip=0 secs=2\n"
        "  pipeline@2-2 rc=1 pass=0 fail=1 skip=0 secs=3\n"
        f"  3 passed, 1 failed, 0 skipped  (1 selected suites, 2 jobs; selection {'a' * 64})\n"
    )
    assert observe(log, BASELINE) == ({"pipeline"}, ["pipeline"], (3, 1, 0))
    for bad in ("1-2", "2-3", "3-2"):
        assert observe(log.replace("2-2", bad), BASELINE).totals is None
    assert observe(log.replace("-2 rc", "-3 rc"), BASELINE).totals is None


def test_map_bound_to_base_and_age(merge_checkout, monkeypatch):
    repo, base, _, tested = merge_checkout
    assert load_map(repo, base, BASELINE) == MAPPING
    assert load_map(repo, tested, BASELINE) is None
    assert load_map(repo, base + "^", BASELINE) is None
    monkeypatch.setattr(time, "time", lambda: 1e12)
    assert load_map(repo, base, BASELINE) is None


def test_docs_and_rust_targets():
    doc = b"M\0mori/README.md\0"
    native = b"M\0" + OPERATOR + b"\0"
    rust = b"M\0mori/jiyuu-mori/tests/linked.rs\0"
    assert select(doc + native, BASELINE, MAPPING).suites == set(PIPELINE)
    assert select(doc + native, BASELINE, MAPPING).rust is None
    assert select(doc + rust, BASELINE, MAPPING).rust == {"linked"}
    assert select(doc + rust, BASELINE, MAPPING).suites == set()
    assert select(native, BASELINE, None).suites == BASELINE
    assert select(doc, BASELINE, MAPPING).suites == BASELINE
    for path in [
        b"justfile",
        b".github/workflows/ci-test.yaml",
        b"mori/scripts/test.sh",
        b"mori/src/foo.h",
        b"mori/docs/unknown.md",
    ]:
        assert (
            select(native + b"M\0" + path + b"\0", BASELINE, MAPPING).suites == BASELINE
        )


@pytest.mark.parametrize(
    ("rust", "rest", "graphql"),
    [
        (["linked"], "linked", "none"),
        (["graphql_relink"], "none", "run"),
        (["stub"], "none", "none"),
        (["graphql_relink", "linked", "stub"], "linked", "run"),
    ],
)
def test_rust_shard_outputs(rust, rest, graphql):
    result = {"selection": "focused", "selected_rust_targets": rust}
    assert job_outputs(result) == (
        f"native=none\nrust={' '.join(rust)}\nrest={rest}\ngraphql={graphql}\n"
    )


def test_production_source_cannot_narrow_even_with_an_entry():
    path = "mori/src/ui/embedded_stub.c"
    mapping = SuiteMap({path: ["httpd"]}, {}, [])
    assert select(b"M\0" + path.encode() + b"\0", BASELINE, mapping).suites == BASELINE
