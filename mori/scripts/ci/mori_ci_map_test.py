import pytest
from mori_ci_map import native_members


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
