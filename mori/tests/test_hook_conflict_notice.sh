#!/usr/bin/env bash
# #1388: a hook client that cannot use the active daemon must say so on stdout
# (systemMessage) - stdout is the only hook channel Claude Code surfaces, so
# stderr-only reporting reads as eternal silence in-session. Requires a
# TEST_SEAMS=1 binary (scripts/test.sh step 5 builds one):
# CBM_TEST_CLIENT_PROTOCOL forces the client's daemon protocol version.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${CBM_TEST_BINARY:-${ROOT}/build/c/codebase-memory-mcp}"
if [[ ! -x "${BINARY}" && -x "${BINARY}.exe" ]]; then
  BINARY="${BINARY}.exe"
fi
if [[ ! -x "${BINARY}" ]]; then
  echo "missing binary: ${BINARY}" >&2
  exit 2
fi

# PRECONDITION, not a skip (same doctrine as tests/test_worker_watchdog.sh): this
# test drives the client protocol seam, which is compiled out of ordinary
# builds. Against a seam-less binary no conflict can ever occur and the failure
# would read as "the notice is missing" instead of "the capability is absent".
if ! LC_ALL=C grep -a -q -F 'CBM_TEST_CLIENT_PROTOCOL' "${BINARY}"; then
  echo "binary lacks the client protocol seam: ${BINARY}" >&2
  echo "  rebuild it with:  make -f Makefile.cbm cbm TEST_SEAMS=1" >&2
  echo "  or run this test through scripts/test.sh, which does that for you." >&2
  exit 2
fi

# shellcheck source=../scripts/test-runtime.sh
source "${ROOT}/scripts/test-runtime.sh"
cbm_test_runtime_init
tmpdir="${CBM_TEST_RUNTIME_ROOT}"
cleanup() {
  CBM_CACHE_DIR="${tmpdir}/cache" "${BINARY}" daemon stop >/dev/null 2>&1 || true
  cbm_test_runtime_cleanup "${BINARY}"
}
trap cleanup EXIT

if ! CBM_CACHE_DIR="${tmpdir}/cache" "${BINARY}" daemon start >"${tmpdir}/daemon-start.log" 2>&1; then
  echo "daemon start failed on this host - cannot exercise the conflict path" >&2
  cat "${tmpdir}/daemon-start.log" >&2
  exit 2
fi
payload='{"session_id":"probe","hook_event_name":"PreToolUse","tool_name":"Grep","tool_input":{"pattern":"x","path":"/tmp"},"cwd":"/tmp"}'
rc=0
out="$(printf '%s' "${payload}" | CBM_CACHE_DIR="${tmpdir}/cache" \
  CBM_TEST_CLIENT_PROTOCOL=1000 \
  "${BINARY}" hook-augment 2>"${tmpdir}/probe.err")" || rc=$?
if [[ ${rc} -ne 0 ]]; then
  echo "hook-augment must fail open (exit 0); got ${rc}" >&2
  cat "${tmpdir}/probe.err" >&2
  exit 1
fi
if ! grep -q "daemon protocol 1000) cannot use the running daemon" "${tmpdir}/probe.err"; then
  echo "the hook did not name both protocol versions on stderr" >&2
  cat "${tmpdir}/probe.err" >&2
  exit 1
fi
if ! printf '%s' "${out}" | grep -q "systemMessage"; then
  echo "conflicted daemon must surface a stdout systemMessage to the hook caller (#1388)" >&2
  echo "stdout was: ${out}" >&2
  exit 1
fi
if ! printf '%s' "${out}" | grep -q "daemon stop"; then
  echo "the systemMessage must carry the daemon-restart guidance (#1388)" >&2
  echo "stdout was: ${out}" >&2
  exit 1
fi

echo "ok: daemon protocol conflicts reach the hook caller as a systemMessage"
