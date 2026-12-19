# Run Mori's Linked Rust Tests Concurrently with cargo-nextest

## Status

Accepted

## Context

> Same hardware. Same tests. Same coverage verified against Cargo. Yet with 64% faster execution.

On the same four-vCPU ARM64 runner type, average test execution fell from
[about 322 seconds with Cargo][cargo] to [115.1 seconds with nextest][nextest].
That is a 64% reduction in elapsed test time. We [verified the same 429 passes
and five ignored tests][verified] by binary, name and outcome across 24
binaries. We did not measure line or branch coverage.

In the [initial warm-cache comparison][warm], the linked Rust check took
437 seconds on a GitHub ARM64 runner and 261 seconds on a laptop.
The [compiler cache][cargo] reused native C and C++
objects. The Rust cache restored dependencies, but CI still built Mori and
linked its tests. Even after subtracting Clippy and compilation, the hosted
runner spent about 344 seconds executing tests.

The command `nproc` reported four available CPUs. In [two control runs][cargo],
`/usr/bin/time -v` measured 84% and 85% CPU usage across the linked step.
One fully occupied CPU would report 100%. The [local four-CPU trials][local]
suggested that overlapping binaries could help. We wanted to see whether the
runner could make progress on other tests while a slow test finished.

[Cargo](https://doc.rust-lang.org/cargo/commands/cargo-test.html) can compile
several targets at once. Within a test binary, Rust's test harness also runs
tests concurrently. Cargo waits for the entire binary to finish before
starting the next one. That can leave CPUs idle between
Mori's 24 binaries. The [GraphQL integration binary][warm] already had a separate job.

## Decision

Use [cargo-nextest](https://nextest.rs/docs/design/how-it-works/) with eight
concurrent tests for the non-GraphQL linked CI job on ARM64 and x64.
Nextest runs each test in its own process and can start a test from another
binary whenever a slot opens. Keep Cargo available for local comparisons.

[PR #1642](https://github.com/Unique-Divine/jiyuu/pull/1642) introduces the
`mori-ci` profile. [Issue #1640](https://github.com/Unique-Divine/jiyuu/issues/1640)
records the investigation and the original warm-cache comparisons.

## Considered Options

We first tested whether overlapping whole binaries could save time.
The [Python experiment](https://github.com/Unique-Divine/jiyuu/blob/1796eaa9/arm64_trial.py)
used `cargo test --no-run` and Cargo's JSON output to locate the executables.
We put the longest-running targets first. The function `run` started one
executable, captured its output and checked its exit status.

```python
from concurrent.futures import ThreadPoolExecutor

with ThreadPoolExecutor(max_workers=3) as pool:
    results = list(pool.map(run, order))
```

Each executable kept its default Rust test threads. Three Python workers
could therefore run more than three tests at once. Nextest counts individual
tests instead. The [three-worker trial][cargo] raised average CPU use from
0.84–0.85 to 1.65–1.80 cores. Even though the `linked` binary slowed from
about 96 to 106 seconds, the suite finished sooner because other binaries
ran alongside it. Waiting on I/O or child processes could explain why
[eight concurrent tests beat four][nextest]. We did not measure wait time
by cause.

### ARM64 measurements

Each row averages two jobs on separate four-vCPU GitHub runners with the
same Mori sources and test selection. All jobs passed the same 429 tests
and ignored the same five. See the [Cargo and Python runs](https://github.com/Unique-Divine/jiyuu/actions/runs/50329780602)
and [nextest runs](https://github.com/Unique-Divine/jiyuu/actions/runs/50369910748).

| Scheduler | Test execution (s) | Linked step (s) | Full linked job (s) |
| --- | ---: | ---: | ---: |
| [Cargo][cargo] | ~322 | 386.5 | 554.5 |
| [Python, 3 binaries][cargo] | ~122 | 174.5 | 336.5 |
| [Nextest, 4 tests][nextest] | 195.7 | 263 | 428.5 |
| [Nextest, 8 tests][nextest] | 115.1 | 172 | 328 |

The linked step includes Clippy, test compilation and execution. We estimated
Cargo and Python execution time by subtracting both Cargo profile times
from the step duration. Nextest reports execution time directly. The full
job also includes setup, replay, parity, smoke checks and cleanup. Other
workflow jobs run separately.

One [warm local ARM64 run][nextest] with eight nextest workers took 111.5 seconds for
execution. The small sample supports a comparison with the hosted runs.
It cannot establish a general hardware speed ratio or an optimal worker count.

### Where the time went

The [full workflow on PR #1642][verified] ran once per architecture. The
table compares those jobs with the earlier two-run ARM64 control average.
All times are rounded to whole seconds. The savings column compares ARM64
only. We have no matching x64 control for this experiment.

| Phase | [Cargo ARM64][cargo] (s) | [Nextest ARM64][arm] (s) | ARM64 saved (s) | [Nextest x64][x64] (s) |
| --- | ---: | ---: | ---: | ---: |
| Compilation, linting and step overhead | 65 | 63 | 2 | 55 |
| Test execution | 322 | 117 | 205 | 125 |
| Rest of linked job | 168 | 160 | 8 | 144 |
| **Full linked job** | **555** | **340** | **215** | **324** |

The linked step took 180 seconds on both architectures. Subtract test
execution from that step to estimate compilation, linting and overhead.
Subtract the step from the full job to get setup, parity, replay, smoke
checks and cleanup. About 95% of the ARM64 time saved came from test
execution (205 of 215 seconds). Small differences in other phases may
reflect run-to-run variation.

## Consequences

In the [two-run trials][nextest], eight nextest workers cut average linked
job time by 41% relative to Cargo (554.5 to 328 seconds).
The Python and nextest job times were close. Nextest handles scheduling,
failure reporting and JUnit output without a custom scheduler. CI must now
pin the runner release and verify both Linux archive checksums on upgrades.

Process isolation changes how tests share global state. Concurrent tests can
still compete for memory, files and ports. The job continues after individual
failures and groups their diagnostics at the end. The [nextest profile](../../jiyuu-mori/nextest.toml)
includes ignored tests in JUnit. The [workflow](../../../.github/workflows/ci-test.yaml)
publishes the combined log and XML report for each architecture.

## How to reassess concurrency

Repeat the comparison when runner resources, the test mix or nextest's
scheduler change.

1. Follow the [linked test instructions](../../README.md#test). Record the
   commit, runner architecture, `nproc`, Rust and nextest versions, and cache
   hits. Keep the same sources, target selection and C reference throughout.
2. Run the Cargo baseline and set `test-threads` in the
   [nextest profile](../../jiyuu-mori/nextest.toml) to 4, 8, 12 and 16 in turn.
   Use at least three warm runs per configuration on each architecture.
   Alternate the order and report cold starts separately.
3. Compare test names and outcomes by binary, including ignored tests.
   Investigate mismatches, intermittent failures and timeouts before
   comparing speed.
4. Record median execution, linked step and full job durations. Use
   `/usr/bin/time -v` for CPU usage and the runner's cgroup memory peak
   when available. A single process's maximum resident size can miss
   concurrent memory pressure.
5. Prefer the lowest worker count whose median job time is within normal
   run-to-run variation of the fastest stable configuration. Publish the
   samples, run links and hardware details with the decision.

[warm]: https://github.com/Unique-Divine/jiyuu/issues/1640#issuecomment-7844909300
[local]: https://github.com/Unique-Divine/jiyuu/issues/1640#issuecomment-7845093909
[cargo]: https://github.com/Unique-Divine/jiyuu/issues/1640#issuecomment-7845638045
[nextest]: https://github.com/Unique-Divine/jiyuu/issues/1640#issuecomment-7851060393
[verified]: https://github.com/Unique-Divine/jiyuu/issues/1640#issuecomment-7851825253
[arm]: https://github.com/Unique-Divine/jiyuu/actions/runs/50375927828/job/155414959147
[x64]: https://github.com/Unique-Divine/jiyuu/actions/runs/50375927828/job/155414959199
