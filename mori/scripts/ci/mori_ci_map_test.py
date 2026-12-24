import pytest
from mori_ci_map import native_members, verify_map


def test_link_membership_includes_shared_runner_and_transitive_cycles():
    symbols = """
tests/test_main.o: main T
tests/test_main.o: suite_a U
tests/test_main.o: suite_b U
tests/test_main.o: probe U
tests/a.o: suite_a T
tests/a.o: call U
tests/b.o: suite_b T
src/shared.o: probe T
src/call.o: call T
src/call.o: callback U
src/impl.o: callback T
src/impl.o: call U
""".strip()
    data = "\n".join("build/c/test-obj/" + row for row in symbols.splitlines())
    assert native_members(data, ["a", "b"]) == {
        "mori/tests/a.c": ["a"],
        "mori/tests/b.c": ["b"],
        "mori/src/call.c": ["a"],
        "mori/src/impl.c": ["a"],
    }
    with pytest.raises(ValueError, match="missing"):
        native_members(data, ["a", "missing"])


def test_rust_archive_connects_c_callers_to_callbacks():
    symbols = """
build/c/test-obj/tests/test_main.o: main T
build/c/test-obj/tests/test_main.o: suite_ui U
build/c/test-obj/tests/test_main.o: suite_httpd U
build/c/test-obj/tests/test_ui.o: suite_ui T
build/c/test-obj/tests/test_ui.o: lookup U
build/c/test-obj/tests/test_httpd.o: suite_httpd T
build/c/test-obj/tests/test_httpd.o: server U
/tmp/libjiyuu_mori.a[server.o]: server T
/tmp/libjiyuu_mori.a[assets.o]: lookup U
build/c/test-obj/src/embedded_stub.o: lookup T
""".strip()
    assert native_members(symbols, ["ui", "httpd"]) == {
        "mori/tests/test_ui.c": ["ui"],
        "mori/tests/test_httpd.c": ["httpd"],
    }


def test_false_entry_with_matching_inputs_fails_verification():
    generated = {"inputs": "same", "native": {"mori/tests/test_ui.c": ["ui"]}}
    saved = {**generated, "observed": 123}
    verify_map(saved, generated)
    saved["native"] = {**generated["native"], "mori/src/ui/embedded_stub.c": ["ui"]}
    with pytest.raises(SystemExit, match="native differs"):
        verify_map(saved, generated)
