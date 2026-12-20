#!/usr/bin/env bash
# Activation-refusal diagnostics must never point at evidence they do not show.
#
# #1416 and #1537 both landed because a refusal printed generic text and told
# the reader to "check the errors above" when nothing was above. The fix:
# every refusal goes through one function that adds the transaction refusal
# note, or cbm_daemon_ipc_validation_detail(), so the message names the check
# that refused.
#
# #1856 showed the fix was incomplete in the way that matters: the property was
# repaired on the paths that had tests and left broken on a sibling call site
# that had none. That emitter validates the cache, rendezvous and log
# directories, so it was the one MOST likely to hold a useful detail, and it
# printed the constant bare. A reporter with a full ProcMon trace still could
# not tell which check refused, because the binary discarded the answer before
# printing.
#
# So the guard here is the CLASS, not the one call site: the refusal text has
# one builder (Diagnostic::message in src/cli/install/activation.rs) and one
# caller (visible_diagnostic in activation_native.rs), which passes both
# details. A future emitter that bypasses it fails this test instead of
# reaching a reporter.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"

python3 - "$ROOT" <<'PY'
from __future__ import annotations

import pathlib
import re
import sys

root = pathlib.Path(sys.argv[1])
failures: list[str] = []


def require(condition: bool, message: str) -> None:
    if not condition:
        failures.append(message)


install = root / "src" / "cli" / "install"
core = (install / "activation.rs").read_text(encoding="utf-8")
native = (install / "activation_native.rs").read_text(encoding="utf-8")

# 1. The refusal text is built in one place and rendered by one caller. A
#    second `.message(` call, or the text written out anywhere else, is an
#    emitter that can drop the detail.
REFUSALS = (
    "activation could not reserve exclusive access",
    "active CBM sessions and operations could not be stopped safely",
)
for source in sorted(install.rglob("*.rs")):
    if source.name.endswith("_test.rs") or source.name == "activation_fake.rs":
        continue
    text = source.read_text(encoding="utf-8")
    relative = source.relative_to(root)
    calls = len(re.findall(r"\.message\(", text))
    require(
        calls == (1 if source.name == "activation_native.rs" else 0),
        f"{relative}: {calls} Diagnostic::message() call(s). Only "
        "visible_diagnostic() in activation_native.rs may render a refusal, "
        "so the message names the check that refused instead of pointing at "
        "errors that were never printed (#1856)",
    )
    if source.name != "activation.rs":
        for refusal in REFUSALS:
            require(
                refusal not in text,
                f"{relative}: holds refusal text outside Diagnostic::message() (#1856)",
            )

# 2. That caller must still pass both attribution channels -- deleting either
#    turns the message back into a dead end.
helper = re.search(r"fn visible_diagnostic\((?:.|\n)*?\n\}\n", native)
require(helper is not None, "visible_diagnostic() not found in activation_native.rs")
body = helper.group(0) if helper else ""
require(
    "cbm_activation_transaction_refusal_note()" in body,
    "visible_diagnostic() must pass the transaction refusal note (#1416)",
)
require(
    "cbm_daemon_ipc_validation_detail()" in body,
    "visible_diagnostic() must pass the daemon validation detail (#1537)",
)
require(".message(&note, &detail)" in body, "visible_diagnostic() must render both details")

# 3. The remedy must be one that works. `icacls /remove:g` silently does nothing
#    to an INHERITED ACE -- and the stock C:\ grant for Authenticated Users
#    reaches every new child directory exactly that way, which is the shape
#    #1856 was reported against. Advice that cannot fix the reported case is
#    worse than none: the command succeeds and the refusal persists.
require(
    "/inheritance:r" in core,
    "the refusal remedy must name icacls /inheritance:r for an inherited grant "
    "-- /remove:g cannot remove one, so the advice fails on the stock C:\\ ACE "
    "that #1856 reported",
)

# 4. And the refusal itself must say which of the two shapes it hit, or the
#    reader cannot choose between those commands.
transaction = root / "src" / "cli" / "activation_transaction" / "windows.rs"
require(
    re.search(r"AceFlags[^\n]*&\s*INHERITED_ACE", transaction.read_text(encoding="utf-8"))
    is not None,
    "The activation transaction must report whether the refusing ACE was "
    "inherited, so the printed remedy matches the grant (#1856)",
)

if failures:
    print("Activation diagnostic contract FAILED:")
    for failure in failures:
        print(f"  - {failure}")
    sys.exit(1)

print("Activation diagnostic contract passed")
PY
