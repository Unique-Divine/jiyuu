import json
from pathlib import Path

from ui_prod_tree import prod_tree


def package(root: Path, path: str, version: str, **fields: object) -> None:
    folder = root / path
    folder.mkdir(parents=True)
    name = path.rsplit("node_modules/", 1)[-1]
    (folder / "package.json").write_text(json.dumps({"name": name, "version": version, **fields}))


def test_tree_follows_node_resolution_and_skips_dev_and_missing(tmp_path: Path) -> None:
    (tmp_path / "package.json").write_text(json.dumps({
        "dependencies": {"a": "1", "@scope/b": "1"},
        "optionalDependencies": {"absent": "1"},
        "devDependencies": {"tool": "1"},
    }))
    package(tmp_path, "node_modules/a", "1.0.0",
            dependencies={"c": "2"}, peerDependencies={"@scope/b": "1", "nopeer": "1"})
    package(tmp_path, "node_modules/a/node_modules/c", "2.0.0")
    package(tmp_path, "node_modules/c", "1.0.0")
    package(tmp_path, "node_modules/@scope/b", "1.0.0", optionalDependencies={"c": "1"})
    package(tmp_path, "node_modules/tool", "1.0.0")

    assert prod_tree(str(tmp_path)) == {"dependencies": {
        "a": {"version": "1.0.0", "dependencies": {
            # The nested copy wins for a; the hoisted one serves @scope/b.
            "c": {"version": "2.0.0", "dependencies": {}},
            "@scope/b": {"version": "1.0.0", "dependencies": {
                "c": {"version": "1.0.0", "dependencies": {}}}},
        }},
        "@scope/b": {"version": "1.0.0", "dependencies": {
            "c": {"version": "1.0.0", "dependencies": {}}}},
    }}


def test_dependency_cycle_ends(tmp_path: Path) -> None:
    (tmp_path / "package.json").write_text(json.dumps({"dependencies": {"a": "1"}}))
    package(tmp_path, "node_modules/a", "1.0.0", dependencies={"b": "1"})
    package(tmp_path, "node_modules/b", "1.0.0", dependencies={"a": "1"})

    assert prod_tree(str(tmp_path)) == {"dependencies": {
        "a": {"version": "1.0.0", "dependencies": {
            "b": {"version": "1.0.0", "dependencies": {"a": {"version": "1.0.0"}}}}},
    }}


def test_missing_manifest_gives_an_empty_tree(tmp_path: Path) -> None:
    assert prod_tree(str(tmp_path)) == {}
