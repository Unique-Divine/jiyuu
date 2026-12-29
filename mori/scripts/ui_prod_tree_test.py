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
        "peerDependencies": {"peer": "1"},
        "devDependencies": {"tool": "1"},
    }))
    package(tmp_path, "node_modules/peer", "1.0.0")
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
        "peer": {"version": "1.0.0", "dependencies": {}},
    }}


def reachable(tree: dict, skip: str) -> set[str]:
    """Names under `tree`, without the subtree of `skip` (as the notices skip native packages)."""
    names: set[str] = set()
    for name, info in (tree.get("dependencies") or {}).items():
        if name != skip:
            names |= {name} | reachable(info, skip)
    return names


def test_cycle_cut_under_one_path_does_not_hide_packages_on_another(tmp_path: Path) -> None:
    (tmp_path / "package.json").write_text(json.dumps({"dependencies": {"native": "1", "b": "1"}}))
    package(tmp_path, "node_modules/native", "1.0.0", os=["linux"], dependencies={"a": "1"})
    package(tmp_path, "node_modules/a", "1.0.0", dependencies={"b": "1", "c": "1"})
    package(tmp_path, "node_modules/b", "1.0.0", dependencies={"a": "1"})
    package(tmp_path, "node_modules/c", "1.0.0")

    # b is first expanded inside a's cycle under native; the root's b must still reach c.
    assert reachable(prod_tree(str(tmp_path)), "native") == {"a", "b", "c"}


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
